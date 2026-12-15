pub mod audit;
pub mod config;
mod desktop;
mod viewer;
pub use viewer::{DesktopCursorUpdate, ViewFrame, ViewerPacket, ViewerPacketKind};
use config::DisplayMode;
use crosslink_protocol::{DesktopCursorShape, DesktopStatus, DesktopStreamConfig, MonitorRect};
mod permissions;
mod session;
#[cfg(test)]
mod recovery_tests;
pub mod state;
pub mod topology;
pub mod vault;

use crate::config::{
    generate_pin, AppConfig, CrossOsKeyMode, EdgeModifierGate, GridPos, PeerProfile,
    RememberedPeer,
};
use crate::state::{
    ActiveFileDragInfo, ClipboardEntryKind, ClipboardHistoryEntry, ConnectedPeerInfo,
    DiscoveredPeerInfo, EngineEvent, EngineSnapshot, LogEntry, OverlayEffectEvent,
    ScreenFrameEvent, UiActionEvent,
};
use crate::topology::{detect_edge_hit, reentry_coords, TopologyMap, HOST_NODE_ID};
use crate::vault::{make_png_thumbnail_data_url, ClipboardVault};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::Local;
use crosslink_capture::{
    is_virtual_display_supported, open_sidecar_display, ScreenStreamer, VirtualDisplayHandle,
};
use crosslink_clipboard::{ClipboardManager, ClipboardOptions, LocalClipboardItem};
use crosslink_input::{
    capture_active_browser_url, check_platform_diagnostics, create_injector, edge_entry_coords,
    focus_window_under_cursor, get_cursor_position, get_screen_info, is_foreground_fullscreen,
    is_left_button_down, lock_workstation, open_url_in_default_browser, parse_hotkey_string,
    probe_drop_target_at_cursor, shorten_display_path, CapturedEvent,
    ClientDragEvent, ClientFileDragWatcher, GlobalHotkey, InputCaptureHandle, InputInjector,
    PlatformDiagnostics, StandaloneHotkeyWatcher,
};
use crosslink_net::crypto::compute_fingerprint;
use crosslink_net::discovery::{local_lan_ipv4, DiscoveryService};
use crosslink_net::transfer::{
    build_file_offers, collect_transfer_entries, receive_bulk_item, send_clipboard_image_bulk,
    send_files, send_pin_image_bulk, send_screen_frame_bulk, BulkReceivedItem, TransferDirection,
    TransferProgress, TransferStatus,
};
use crosslink_net::wol::{local_primary_mac_address, send_wol_magic_packet};
use crosslink_net::{accept_handshake, connect_handshake, UdpFastClient, UdpFastHost, UdpPeerHandle};
use crosslink_protocol::{
    ChannelKind, ClipboardPayload, ControlMessage, DeviceIdentity, DeviceRole, DiscoveryBeacon,
    DropTargetInfo, DropTargetKind, Edge, FileDropBehavior, FileOfferEntry, HandoffKind,
    InputEvent, KeyCode, MouseButton, OsKind, ScreenInfo, StreamQuality, TopologyDeviceSnapshot,
    PROTOCOL_VERSION,
};
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, info, warn};
use uuid::Uuid;

const CLIPBOARD_IMAGE_BULK_THRESHOLD: usize = 64 * 1024;
const MOUSE_COALESCE_WINDOW: Duration = Duration::from_millis(4);
const HEADLESS_NATIVE_COALESCE_WINDOW: Duration = Duration::from_millis(2);
const HEADLESS_NATIVE_EXIT_PUSH_PX: i32 = 16;

#[inline]
fn screen_norm_coords(screen: &ScreenInfo, x: i32, y: i32) -> (f32, f32) {
    let max_dx = (screen.virtual_width - 1).max(1) as f32;
    let max_dy = (screen.virtual_height - 1).max(1) as f32;
    (
        ((x - screen.virtual_x) as f32 / max_dx).clamp(0.0, 1.0),
        ((y - screen.virtual_y) as f32 / max_dy).clamp(0.0, 1.0),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeadlessDisplayMap {
    /// Host physical monitor rect `(left, top, right, bottom)`.
    host_monitor: (i32, i32, i32, i32),
    /// Exact content rect `(left, top, right, bottom)` inside `host_monitor` where the paired
    /// remote monitor's frame is rendered (`object-fit: contain`).
    host_content: (i32, i32, i32, i32),
    /// Paired remote monitor rect `(left, top, right, bottom)` in remote virtual desktop coords.
    remote_monitor: (i32, i32, i32, i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeadlessNativeLayout {
    displays: Vec<HeadlessDisplayMap>,
    /// Outer bounding box `(left, top, right, bottom)` of the headless display region.
    /// Single display uses `host_content` (keeping the cursor inside letterboxed content);
    /// multi-display uses the bounding box of all paired `host_monitor` rects.
    outer_bounds: (i32, i32, i32, i32),
    /// True when Win32 `ClipCursor(&outer_bounds)` is safe (single display, or multiple monitors
    /// that tile `outer_bounds` with zero empty notches). False for L-shaped/staggered monitors.
    apply_clip: bool,
    /// Remote virtual desktop `(virtual_x, virtual_y, virtual_width, virtual_height)`.
    remote_virtual: (i32, i32, i32, i32),
}

fn compute_content_rect_in_monitor(
    host_mon: &MonitorRect,
    remote_w: i32,
    remote_h: i32,
) -> (i32, i32, i32, i32) {
    let mx = host_mon.x;
    let my = host_mon.y;
    let mw = host_mon.width.max(2);
    let mh = host_mon.height.max(2);
    let fw = remote_w.max(2) as f64;
    let fh = remote_h.max(2) as f64;
    let vw = mw as f64;
    let vh = mh as f64;
    let scale = (vw / fw).min(vh / fh);
    let rw = (fw * scale).round().clamp(2.0, vw) as i32;
    let rh = (fh * scale).round().clamp(2.0, vh) as i32;
    let ox = mx + ((mw - rw) / 2).max(0);
    let oy = my + ((mh - rh) / 2).max(0);
    (ox, oy, ox + rw, oy + rh)
}

/// Build the piecewise-linear 1..=4 monitor coordinate layout between the Host's physical
/// headless viewer windows and the remote workstation's extended displays.
fn compute_headless_native_layout(
    host_screen: &ScreenInfo,
    remote_screen: &ScreenInfo,
    paired_monitors: Option<&[(MonitorRect, MonitorRect)]>,
) -> HeadlessNativeLayout {
    let fallback_pairs: Vec<(MonitorRect, MonitorRect)>;
    let pairs: &[(MonitorRect, MonitorRect)] = match paired_monitors {
        Some(p) if !p.is_empty() => p,
        _ => {
            let hm = host_screen
                .monitors
                .iter()
                .find(|m| m.is_primary)
                .cloned()
                .unwrap_or(MonitorRect {
                    x: host_screen.virtual_x,
                    y: host_screen.virtual_y,
                    width: host_screen.virtual_width.max(2),
                    height: host_screen.virtual_height.max(2),
                    scale_factor: 1.0,
                    is_primary: true,
                });
            let rm = remote_screen
                .monitors
                .iter()
                .find(|m| m.is_primary)
                .cloned()
                .unwrap_or(MonitorRect {
                    x: remote_screen.virtual_x,
                    y: remote_screen.virtual_y,
                    width: remote_screen.virtual_width.max(2),
                    height: remote_screen.virtual_height.max(2),
                    scale_factor: 1.0,
                    is_primary: true,
                });
            fallback_pairs = vec![(hm, rm)];
            &fallback_pairs
        }
    };

    let mut displays = Vec::with_capacity(pairs.len());
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    let mut area_sum: i64 = 0;

    for (hm, rm) in pairs {
        let hw = hm.width.max(2);
        let hh = hm.height.max(2);
        let rw = rm.width.max(2);
        let rh = rm.height.max(2);
        let host_monitor = (hm.x, hm.y, hm.x.saturating_add(hw), hm.y.saturating_add(hh));
        let host_content = compute_content_rect_in_monitor(hm, rw, rh);
        let remote_monitor = (rm.x, rm.y, rm.x.saturating_add(rw), rm.y.saturating_add(rh));
        min_x = min_x.min(host_monitor.0);
        min_y = min_y.min(host_monitor.1);
        max_x = max_x.max(host_monitor.2);
        max_y = max_y.max(host_monitor.3);
        area_sum = area_sum.saturating_add((hw as i64) * (hh as i64));
        displays.push(HeadlessDisplayMap {
            host_monitor,
            host_content,
            remote_monitor,
        });
    }

    let (outer_bounds, apply_clip) = if displays.len() == 1 {
        (displays[0].host_content, true)
    } else {
        let bounds = (min_x, min_y, max_x, max_y);
        let outer_area = (max_x as i64 - min_x as i64).max(0) * (max_y as i64 - min_y as i64).max(0);
        (bounds, outer_area > 0 && area_sum == outer_area)
    };

    HeadlessNativeLayout {
        displays,
        outer_bounds,
        apply_clip,
        remote_virtual: (
            remote_screen.virtual_x,
            remote_screen.virtual_y,
            remote_screen.virtual_width.max(2),
            remote_screen.virtual_height.max(2),
        ),
    }
}

#[inline]
fn pick_headless_display(layout: &HeadlessNativeLayout, x: i32, y: i32) -> &HeadlessDisplayMap {
    if layout.displays.len() == 1 {
        return &layout.displays[0];
    }
    if let Some(found) = layout
        .displays
        .iter()
        .find(|d| x >= d.host_monitor.0 && x < d.host_monitor.2 && y >= d.host_monitor.1 && y < d.host_monitor.3)
    {
        return found;
    }
    layout
        .displays
        .iter()
        .min_by_key(|d| {
            let cx = x.clamp(d.host_monitor.0, d.host_monitor.2 - 1);
            let cy = y.clamp(d.host_monitor.1, d.host_monitor.3 - 1);
            let dx = (x - cx) as i64;
            let dy = (y - cy) as i64;
            dx * dx + dy * dy
        })
        .unwrap_or(&layout.displays[0])
}

/// Piecewise-linearly map a Host physical cursor coordinate `(x, y)` through the containing
/// display's content rect into remote virtual pixel coords AND normalized `VIRTUALDESK` `(0..1)`.
#[inline]
fn map_headless_native_cursor(
    layout: &HeadlessNativeLayout,
    x: i32,
    y: i32,
) -> ((f32, f32), (i32, i32)) {
    let d = pick_headless_display(layout, x, y);
    let (cl, ct, cr, cb) = d.host_content;
    let u = ((x - cl) as f32 / (cr - cl - 1).max(1) as f32).clamp(0.0, 1.0);
    let v = ((y - ct) as f32 / (cb - ct - 1).max(1) as f32).clamp(0.0, 1.0);

    let (rl, rt, rr, rb) = d.remote_monitor;
    let rx = rl + ((rr - rl - 1).max(1) as f32 * u).round() as i32;
    let ry = rt + ((rb - rt - 1).max(1) as f32 * v).round() as i32;

    let (vx, vy, vw, vh) = layout.remote_virtual;
    let norm_x = ((rx - vx) as f32 / (vw - 1).max(1) as f32).clamp(0.0, 1.0);
    let norm_y = ((ry - vy) as f32 / (vh - 1).max(1) as f32).clamp(0.0, 1.0);
    ((norm_x, norm_y), (rx, ry))
}

/// Compute initial physical cursor entry point inside an actual paired display touching
/// `entry_edge` (never landing in an L-shaped dead notch) inset slightly from the border.
fn headless_native_entry_coords(
    layout: &HeadlessNativeLayout,
    entry_edge: Edge,
    normalized_pos: f32,
) -> (i32, i32) {
    let pos = normalized_pos.clamp(0.02, 0.98);
    let (ol, ot, or, ob) = layout.outer_bounds;
    let candidates: Vec<&HeadlessDisplayMap> = match entry_edge {
        Edge::Left => layout
            .displays
            .iter()
            .filter(|d| d.host_monitor.0 == ol || d.host_content.0 == ol)
            .collect(),
        Edge::Right => layout
            .displays
            .iter()
            .filter(|d| d.host_monitor.2 == or || d.host_content.2 == or)
            .collect(),
        Edge::Top => layout
            .displays
            .iter()
            .filter(|d| d.host_monitor.1 == ot || d.host_content.1 == ot)
            .collect(),
        Edge::Bottom => layout
            .displays
            .iter()
            .filter(|d| d.host_monitor.3 == ob || d.host_content.3 == ob)
            .collect(),
    };
    let pool: Vec<&HeadlessDisplayMap> = if candidates.is_empty() {
        layout.displays.iter().collect()
    } else {
        candidates
    };

    match entry_edge {
        Edge::Left | Edge::Right => {
            let min_y = pool.iter().map(|d| d.host_content.1).min().unwrap_or(ot);
            let max_y = pool.iter().map(|d| d.host_content.3).max().unwrap_or(ob);
            let target_y = min_y + ((max_y - min_y - 1).max(1) as f32 * pos).round() as i32;
            let disp = pool
                .iter()
                .min_by_key(|d| {
                    let cy = target_y.clamp(d.host_content.1, d.host_content.3 - 1);
                    (target_y - cy).abs()
                })
                .copied()
                .unwrap_or(&layout.displays[0]);
            let (l, t, r, b) = disp.host_content;
            let inset_x = 6.min((r - l).max(2) / 4);
            let y = target_y.clamp(t, (b - 1).max(t));
            if entry_edge == Edge::Left {
                (l + inset_x, y)
            } else {
                (r - 1 - inset_x, y)
            }
        }
        Edge::Top | Edge::Bottom => {
            let min_x = pool.iter().map(|d| d.host_content.0).min().unwrap_or(ol);
            let max_x = pool.iter().map(|d| d.host_content.2).max().unwrap_or(or);
            let target_x = min_x + ((max_x - min_x - 1).max(1) as f32 * pos).round() as i32;
            let disp = pool
                .iter()
                .min_by_key(|d| {
                    let cx = target_x.clamp(d.host_content.0, d.host_content.2 - 1);
                    (target_x - cx).abs()
                })
                .copied()
                .unwrap_or(&layout.displays[0]);
            let (l, t, r, b) = disp.host_content;
            let inset_y = 6.min((b - t).max(2) / 4);
            let x = target_x.clamp(l, (r - 1).max(l));
            if entry_edge == Edge::Top {
                (x, t + inset_y)
            } else {
                (x, b - 1 - inset_y)
            }
        }
    }
}

/// Evaluate whether an outward boundary push in native hardware-cursor mode crosses an outer
/// edge of the headless layout, respecting each edge monitor's corner dead-zone.
fn eval_headless_exit_edge(
    layout: &HeadlessNativeLayout,
    x: i32,
    y: i32,
    push_x: i32,
    push_y: i32,
    dead_zone: i32,
) -> Option<(Edge, f32)> {
    let disp = pick_headless_display(layout, x, y);
    let (ol, ot, or, ob) = layout.outer_bounds;
    let (dl, dt, dr, db) = if layout.displays.len() == 1 {
        disp.host_content
    } else {
        disp.host_monitor
    };

    if push_x <= -HEADLESS_NATIVE_EXIT_PUSH_PX
        && dl == ol
        && y >= dt + dead_zone
        && y <= db - 1 - dead_zone
    {
        let min_y = layout
            .displays
            .iter()
            .filter(|d| (if layout.displays.len() == 1 { d.host_content.0 } else { d.host_monitor.0 }) == ol)
            .map(|d| if layout.displays.len() == 1 { d.host_content.1 } else { d.host_monitor.1 })
            .min()
            .unwrap_or(dt);
        let max_y = layout
            .displays
            .iter()
            .filter(|d| (if layout.displays.len() == 1 { d.host_content.0 } else { d.host_monitor.0 }) == ol)
            .map(|d| if layout.displays.len() == 1 { d.host_content.3 } else { d.host_monitor.3 })
            .max()
            .unwrap_or(db);
        let norm_y = ((y - min_y) as f32 / (max_y - min_y - 1).max(1) as f32).clamp(0.0, 1.0);
        return Some((Edge::Left, norm_y));
    }
    if push_x >= HEADLESS_NATIVE_EXIT_PUSH_PX
        && dr == or
        && y >= dt + dead_zone
        && y <= db - 1 - dead_zone
    {
        let min_y = layout
            .displays
            .iter()
            .filter(|d| (if layout.displays.len() == 1 { d.host_content.2 } else { d.host_monitor.2 }) == or)
            .map(|d| if layout.displays.len() == 1 { d.host_content.1 } else { d.host_monitor.1 })
            .min()
            .unwrap_or(dt);
        let max_y = layout
            .displays
            .iter()
            .filter(|d| (if layout.displays.len() == 1 { d.host_content.2 } else { d.host_monitor.2 }) == or)
            .map(|d| if layout.displays.len() == 1 { d.host_content.3 } else { d.host_monitor.3 })
            .max()
            .unwrap_or(db);
        let norm_y = ((y - min_y) as f32 / (max_y - min_y - 1).max(1) as f32).clamp(0.0, 1.0);
        return Some((Edge::Right, norm_y));
    }
    if push_y <= -HEADLESS_NATIVE_EXIT_PUSH_PX
        && dt == ot
        && x >= dl + dead_zone
        && x <= dr - 1 - dead_zone
    {
        let min_x = layout
            .displays
            .iter()
            .filter(|d| (if layout.displays.len() == 1 { d.host_content.1 } else { d.host_monitor.1 }) == ot)
            .map(|d| if layout.displays.len() == 1 { d.host_content.0 } else { d.host_monitor.0 })
            .min()
            .unwrap_or(dl);
        let max_x = layout
            .displays
            .iter()
            .filter(|d| (if layout.displays.len() == 1 { d.host_content.1 } else { d.host_monitor.1 }) == ot)
            .map(|d| if layout.displays.len() == 1 { d.host_content.2 } else { d.host_monitor.2 })
            .max()
            .unwrap_or(dr);
        let norm_x = ((x - min_x) as f32 / (max_x - min_x - 1).max(1) as f32).clamp(0.0, 1.0);
        return Some((Edge::Top, norm_x));
    }
    if push_y >= HEADLESS_NATIVE_EXIT_PUSH_PX
        && db == ob
        && x >= dl + dead_zone
        && x <= dr - 1 - dead_zone
    {
        let min_x = layout
            .displays
            .iter()
            .filter(|d| (if layout.displays.len() == 1 { d.host_content.3 } else { d.host_monitor.3 }) == ob)
            .map(|d| if layout.displays.len() == 1 { d.host_content.0 } else { d.host_monitor.0 })
            .min()
            .unwrap_or(dl);
        let max_x = layout
            .displays
            .iter()
            .filter(|d| (if layout.displays.len() == 1 { d.host_content.3 } else { d.host_monitor.3 }) == ob)
            .map(|d| if layout.displays.len() == 1 { d.host_content.2 } else { d.host_monitor.2 })
            .max()
            .unwrap_or(dr);
        let norm_x = ((x - min_x) as f32 / (max_x - min_x - 1).max(1) as f32).clamp(0.0, 1.0);
        return Some((Edge::Bottom, norm_x));
    }
    None
}

/// Compute the Host cursor landing coordinates when exiting a headless session back to Host.
///
/// When a single-screen headless peer was sharing one monitor of a multi-monitor Host (e.g.,
/// Host Left monitor when headless is on the Left, or Host Right monitor when headless is on
/// the Right), exiting across the interior bezel toward an adjacent Host monitor glides the
/// cursor straight across that bezel instead of teleporting back to the outer edge.
fn headless_exit_reentry_coords(
    host_screen: &ScreenInfo,
    paired_host_monitors: Option<&[MonitorRect]>,
    out_edge: Edge,
    norm_pos: f32,
) -> (i32, i32) {
    if let Some([hm]) = paired_host_monitors {
        if host_screen.monitors.len() > 1 {
            let pos = norm_pos.clamp(0.0, 1.0);
            let hm_r = hm.x.saturating_add(hm.width.max(2));
            let hm_b = hm.y.saturating_add(hm.height.max(2));
            match out_edge {
                Edge::Right => {
                    let exit_y = hm.y + ((hm.height - 1).max(1) as f32 * pos).round() as i32;
                    if let Some(other) = host_screen
                        .monitors
                        .iter()
                        .filter(|m| *m != hm && m.x >= hm_r - 2)
                        .min_by_key(|m| {
                            let gap = (m.x - hm_r).abs();
                            let cy = exit_y.clamp(m.y, m.y.saturating_add(m.height.max(1)) - 1);
                            (gap, (exit_y - cy).abs())
                        })
                    {
                        let inset_x = 10.min(other.width.max(2) / 4);
                        let inset_y = 4.min(other.height.max(2) / 4);
                        let ry = exit_y.clamp(
                            other.y + inset_y,
                            other.y.saturating_add(other.height.max(2)) - 1 - inset_y,
                        );
                        return (other.x + inset_x, ry);
                    }
                }
                Edge::Left => {
                    let exit_y = hm.y + ((hm.height - 1).max(1) as f32 * pos).round() as i32;
                    if let Some(other) = host_screen
                        .monitors
                        .iter()
                        .filter(|m| *m != hm && m.x.saturating_add(m.width) <= hm.x + 2)
                        .min_by_key(|m| {
                            let gap = (hm.x - m.x.saturating_add(m.width)).abs();
                            let cy = exit_y.clamp(m.y, m.y.saturating_add(m.height.max(1)) - 1);
                            (gap, (exit_y - cy).abs())
                        })
                    {
                        let inset_x = 10.min(other.width.max(2) / 4);
                        let inset_y = 4.min(other.height.max(2) / 4);
                        let ry = exit_y.clamp(
                            other.y + inset_y,
                            other.y.saturating_add(other.height.max(2)) - 1 - inset_y,
                        );
                        return (other.x.saturating_add(other.width.max(2)) - 1 - inset_x, ry);
                    }
                }
                Edge::Bottom => {
                    let exit_x = hm.x + ((hm.width - 1).max(1) as f32 * pos).round() as i32;
                    if let Some(other) = host_screen
                        .monitors
                        .iter()
                        .filter(|m| *m != hm && m.y >= hm_b - 2)
                        .min_by_key(|m| {
                            let gap = (m.y - hm_b).abs();
                            let cx = exit_x.clamp(m.x, m.x.saturating_add(m.width.max(1)) - 1);
                            (gap, (exit_x - cx).abs())
                        })
                    {
                        let inset_x = 4.min(other.width.max(2) / 4);
                        let inset_y = 10.min(other.height.max(2) / 4);
                        let rx = exit_x.clamp(
                            other.x + inset_x,
                            other.x.saturating_add(other.width.max(2)) - 1 - inset_x,
                        );
                        return (rx, other.y + inset_y);
                    }
                }
                Edge::Top => {
                    let exit_x = hm.x + ((hm.width - 1).max(1) as f32 * pos).round() as i32;
                    if let Some(other) = host_screen
                        .monitors
                        .iter()
                        .filter(|m| *m != hm && m.y.saturating_add(m.height) <= hm.y + 2)
                        .min_by_key(|m| {
                            let gap = (hm.y - m.y.saturating_add(m.height)).abs();
                            let cx = exit_x.clamp(m.x, m.x.saturating_add(m.width.max(1)) - 1);
                            (gap, (exit_x - cx).abs())
                        })
                    {
                        let inset_x = 4.min(other.width.max(2) / 4);
                        let inset_y = 10.min(other.height.max(2) / 4);
                        let rx = exit_x.clamp(
                            other.x + inset_x,
                            other.x.saturating_add(other.width.max(2)) - 1 - inset_x,
                        );
                        return (rx, other.y.saturating_add(other.height.max(2)) - 1 - inset_y);
                    }
                }
            }
        }
    }
    reentry_coords(host_screen, out_edge.opposite(), norm_pos)
}

#[inline]
fn send_headless_abs(hr: &mut HotRemoteState, norm_x: f32, norm_y: f32) {
    let nx = norm_x.clamp(0.0, 1.0);
    let ny = norm_y.clamp(0.0, 1.0);
    if hr.udp_mouse_abs_capable
        && hr
            .udp_peer
            .as_ref()
            .is_some_and(|u| u.send_mouse_abs(nx, ny))
    {
        hr.last_abs_sent_udp = Some((nx, ny));
        return;
    }
    hr.last_abs_sent_udp = None;
    if hr
        .control_tx
        .try_send(ControlMessage::Input(InputEvent::MouseMoveAbs {
            norm_x: nx,
            norm_y: ny,
        }))
        .is_err()
    {
        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
    }
}

/// Before sending a TCP click or scroll event, flush the latest UDP absolute position inline on
/// TCP so a TCP click can never overtake a 0.5ms-in-flight UDP move and click the previous pixel.
#[inline]
fn flush_udp_abs_before_tcp_action(hr: &mut HotRemoteState) {
    if let Some((norm_x, norm_y)) = hr.last_abs_sent_udp.take() {
        let _ = hr
            .control_tx
            .try_send(ControlMessage::Input(InputEvent::MouseMoveAbs {
                norm_x,
                norm_y,
            }));
    }
}

#[cfg(target_os = "windows")]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(u_period: u32) -> u32;
    fn timeEndPeriod(u_period: u32) -> u32;
}

/// RAII 1ms timer resolution guard on Windows so the 4ms mouse micro-coalescer and
/// 90ms anti-DTIM Wi-Fi keepalive avoid Windows' default 15.625ms scheduler quantization.
struct HighResTimerGuard;

impl HighResTimerGuard {
    fn acquire() -> Self {
        #[cfg(target_os = "windows")]
        unsafe {
            timeBeginPeriod(1);
        }
        Self
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            timeEndPeriod(1);
        }
    }
}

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
    ScreenFrame {
        device_id: String,
        monitor_index: u32,
        width: u32,
        height: u32,
        quality: StreamQuality,
        jpeg_bytes: Vec<u8>,
    },
    PinImage {
        pin_id: String,
        target_device_id: Option<String>,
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
}

struct PeerHandle {
    desktop_status: DesktopStatus,
    desktop_capable: bool,
    desktop_v5_capable: bool,
    udp_mouse_abs_capable: bool,
    identity: DeviceIdentity,
    ip: String,
    mac_address: Option<String>,
    virtual_display_supported: bool,
    screen_streaming: bool,
    // A Mac must confirm its grant on each new connection before taking focus.
    inject_ready: Option<bool>,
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
    target_kind: Option<DropTargetKind>,
    target_label: Option<String>,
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
    target: DropTargetInfo,
    drop_norm_pos: Option<(f32, f32)>,
    reply_tx: Option<mpsc::Sender<ControlMessage>>,
    saved_paths: Option<(PathBuf, Vec<PathBuf>)>,
    /// True when Host pulled focus back from Client during a Client -> Host drag and is
    /// watching Host's own physical LButton (so synthetic Client release from `Leave` is ignored).
    watch_local_lbutton: bool,
}

/// Apply the configured cross-OS modifier mapping between Host and Client.
/// - Same OS family (Win<->Win or Mac<->Mac): pass through unmodified.
/// - `TargetNative` (default): Mac follows Mac native keys (Ctrl->Control, Win->Cmd, Alt->Option);
///   Windows follows Windows native keys (Control->Ctrl, Cmd->Win, Option->Alt).
/// - `SwapCtrlMeta`: swaps Ctrl <-> Command (Meta) for unified Ctrl+C / Cmd+C muscle memory.
/// - `PhysicalMac`: swaps Alt <-> Meta so the thumb key next to Spacebar acts as macOS Command.
#[inline]
fn map_cross_os_key(
    code: KeyCode,
    local_os: OsKind,
    remote_os: OsKind,
    mode: CrossOsKeyMode,
) -> KeyCode {
    let cross_mac = (local_os == OsKind::MacOS) != (remote_os == OsKind::MacOS);
    if !cross_mac {
        return code;
    }
    match mode {
        CrossOsKeyMode::TargetNative => code,
        CrossOsKeyMode::SwapCtrlMeta => code.swap_ctrl_meta(),
        CrossOsKeyMode::PhysicalMac => code.swap_alt_meta(),
    }
}

/// Thread-local cache inside `crosslink-host-router` so high-frequency `MouseMoveRel`
/// events bypass `RwLock` and `ScreenInfo` clones completely while applying per-device ergonomics.
struct HotRemoteState {
    version: u64,
    device_id: String,
    #[allow(dead_code)]
    device_name: String,
    os: OsKind,
    screen: ScreenInfo,
    cursor_x: i32,
    cursor_y: i32,
    rem_x: f32,
    rem_y: f32,
    profile: PeerProfile,
    control_tx: mpsc::Sender<ControlMessage>,
    udp_peer: Option<Arc<UdpPeerHandle>>,
    udp_mouse_abs_capable: bool,
    headless_native_layout: Option<HeadlessNativeLayout>,
    last_abs_sent_udp: Option<(f32, f32)>,
    key_mode: CrossOsKeyMode,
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
    viewer: Option<viewer::Viewer>,
    desktop_multi_fallback_until: HashMap<String, Instant>,
    blocked_edge: Option<Edge>,
    sender: desktop::Sender,
    grant_id: String,
    role: DeviceRole,
    paused: bool,
    config: AppConfig,
    local_screen: ScreenInfo,
    local_fingerprint: String,
    local_mac_address: Option<String>,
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
    sidecar_active_peer_id: Option<String>,
    sidecar_is_virtual: bool,
    peers: HashMap<String, PeerHandle>,
    topology: TopologyMap,
    pending_offers: HashMap<String, Vec<(String, PathBuf, u64)>>,
    pending_offer_order: VecDeque<String>,
    outgoing_file_drag: Option<OutgoingFileDrag>,
    incoming_file_drag: Option<IncomingFileDrag>,
    /// Active remote carry-mode sticky Pin handed off from Host -> `(target_device_id, pin_id)`.
    carrying_pin: Option<(String, String)>,
    transfers: HashMap<String, TransferProgress>,
    transfer_order: VecDeque<String>,
    clipboard_history: VecDeque<ClipboardHistoryEntry>,
    vault: ClipboardVault,
    logs: VecDeque<LogEntry>,
    capture_handle: Option<Arc<Box<dyn InputCaptureHandle>>>,
    udp_host: Option<Arc<UdpFastHost>>,
    session_shutdown: Option<watch::Sender<bool>>,
    session_task: Option<tokio::task::JoinHandle<()>>,
}

pub struct KvmEngine {
    config_file: PathBuf,
    session_gate: tokio::sync::Mutex<()>,
    closing: AtomicBool,
    inner: Arc<RwLock<RuntimeInner>>,
    clipboard: Arc<ClipboardManager>,
    discovery: RwLock<Option<DiscoveryService>>,
    client_injector: RwLock<Option<Arc<Box<dyn InputInjector>>>>,
    host_injector: RwLock<Option<Arc<Box<dyn InputInjector>>>>,
    client_udp_handle: RwLock<Option<Arc<UdpFastClient>>>,
    screen_streamer: RwLock<Option<ScreenStreamer>>,
    sidecar_streamer: RwLock<Option<ScreenStreamer>>,
    virtual_display: RwLock<Option<VirtualDisplayHandle>>,
    standalone_hotkey: RwLock<Option<StandaloneHotkeyWatcher>>,
    client_file_drag_watcher: RwLock<Option<Arc<ClientFileDragWatcher>>>,
    events_tx: broadcast::Sender<EngineEvent>,
    clipboard_seq: Arc<AtomicU64>,
    paused_atomic: Arc<AtomicBool>,
    carrying_pin_active: Arc<AtomicBool>,
    remote_left_down: AtomicBool,
    last_edge_probe_ms: AtomicU64,
    last_fs_guard_log_ms: AtomicU64,
    last_switch_ms: AtomicU64,
    last_snip_trigger_ms: AtomicU64,
    hot_state_version: Arc<AtomicU64>,
    services_started: AtomicBool,
    last_snapshot_emit_ms: AtomicU64,
    snapshot_pending: AtomicBool,
    last_transfer_emit_ms: AtomicU64,
    cached_local_ip: RwLock<(Instant, String)>,
    cached_diagnostics: RwLock<(Instant, PlatformDiagnostics)>,
    viewer_session_notify: Arc<tokio::sync::Notify>,
    desktop_viewer_active: Arc<AtomicBool>,
    desktop_viewer_pending: Arc<AtomicBool>,
    desktop_native_cursor: Arc<AtomicBool>,
    desktop_cursor_packed: AtomicU64,
    desktop_cursor_seq: AtomicU32,
    desktop_cursor_ms: AtomicU64,
    desktop_cursor_shape: RwLock<DesktopCursorShape>,
    desktop_cursor_shape_seq: AtomicU32,
    desktop_cursor_notify: Arc<tokio::sync::Notify>,
    desktop_viewer_caps: RwLock<HashMap<usize, DesktopStreamConfig>>,
    desktop_caps_reported: AtomicBool,
    desktop_caps_notify: Arc<tokio::sync::Notify>,
    client_host_uipi_capable: AtomicBool,
    client_uipi_last_check_ms: AtomicU64,
    client_uipi_last_notice_ms: AtomicU64,
    client_uipi_was_blocked: AtomicBool,
    host_uipi_last_notice_ms: AtomicU64,
}

impl KvmEngine {
    pub fn new() -> Arc<Self> {
        Self::with_storage(config::config_path(), ClipboardVault::load_or_new())
    }

    fn with_storage(config_file: PathBuf, vault: ClipboardVault) -> Arc<Self> {
        let config = AppConfig::load_from(&config_file);
        let local_screen = get_screen_info();
        tracing::info!(target: "crosslink_audit", event = "device.ready", device = audit::id(&config.device_id),
            width = local_screen.virtual_width, height = local_screen.virtual_height, mode = ?config.cross_os_key_mode);
        for (index, monitor) in local_screen.monitors.iter().enumerate() {
            tracing::debug!(target: "crosslink_audit", event = "screen.monitor", index,
                width = monitor.width, height = monitor.height, scale = monitor.scale_factor, primary = monitor.is_primary);
        }
        let local_fingerprint = compute_fingerprint(&config.device_id);
        let local_mac_address = local_primary_mac_address();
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
        let (events_tx, _) = broadcast::channel(256);

        let default_viewer_caps = DesktopStreamConfig {
            supports_h264: cfg!(any(windows, target_os = "macos")),
            // Preserve the Windows workstation's native resolution 1:1 (up to 4K 3840x2160)
            // so Retina / 2K / 4K screens never get downscaled to 1080p before display.
            max_width: 3840,
            max_height: 2160,
            target_fps: 60,
        };

        let inner = Arc::new(RwLock::new(RuntimeInner {
            role: DeviceRole::Stopped,
            paused: false,
            config,
            local_screen,
            local_fingerprint,
            local_mac_address,
            active_target: ActiveTarget::Local,
            client_connected_host: None,
            client_host_device_id: None,
            client_status_message: "未连接".to_string(),
            viewer: None,
            desktop_multi_fallback_until: HashMap::new(),
            blocked_edge: None,
            sender: desktop::Sender::default(),
            grant_id: String::new(),
            client_is_focused: false,
            client_topology_devices: Vec::new(),
            client_active_focus_id: None,
            client_control_tx: None,
            client_bulk_tx: None,
            client_udp_active: false,
            sidecar_active_peer_id: None,
            sidecar_is_virtual: false,
            peers: HashMap::new(),
            topology,
            pending_offers: HashMap::new(),
            pending_offer_order: VecDeque::with_capacity(20),
            outgoing_file_drag: None,
            incoming_file_drag: None,
            carrying_pin: None,
            transfers: HashMap::new(),
            transfer_order: VecDeque::with_capacity(32),
            clipboard_history: VecDeque::with_capacity(32),
            vault,
            logs: VecDeque::with_capacity(120),
            capture_handle: None,
            udp_host: None,
            session_shutdown: None,
            session_task: None,
        }));

        let engine = Arc::new(Self {
            config_file,
            session_gate: tokio::sync::Mutex::new(()),
            closing: AtomicBool::new(false),
            inner,
            clipboard,
            discovery: RwLock::new(None),
            client_injector: RwLock::new(None),
            host_injector: RwLock::new(None),
            client_udp_handle: RwLock::new(None),
            screen_streamer: RwLock::new(None),
            sidecar_streamer: RwLock::new(None),
            virtual_display: RwLock::new(None),
            standalone_hotkey: RwLock::new(None),
            client_file_drag_watcher: RwLock::new(None),
            events_tx,
            clipboard_seq: Arc::new(AtomicU64::new(1)),
            paused_atomic: Arc::new(AtomicBool::new(false)),
            carrying_pin_active: Arc::new(AtomicBool::new(false)),
            remote_left_down: AtomicBool::new(false),
            last_edge_probe_ms: AtomicU64::new(0),
            last_fs_guard_log_ms: AtomicU64::new(0),
            last_switch_ms: AtomicU64::new(0),
            last_snip_trigger_ms: AtomicU64::new(0),
            hot_state_version: Arc::new(AtomicU64::new(1)),
            services_started: AtomicBool::new(false),
            last_snapshot_emit_ms: AtomicU64::new(0),
            snapshot_pending: AtomicBool::new(false),
            last_transfer_emit_ms: AtomicU64::new(0),
            cached_local_ip: RwLock::new((Instant::now(), local_lan_ipv4())),
            cached_diagnostics: RwLock::new((Instant::now(), check_platform_diagnostics())),
            viewer_session_notify: Arc::new(tokio::sync::Notify::new()),
            desktop_viewer_active: Arc::new(AtomicBool::new(false)),
            desktop_viewer_pending: Arc::new(AtomicBool::new(false)),
            desktop_native_cursor: Arc::new(AtomicBool::new(false)),
            desktop_cursor_packed: AtomicU64::new(u64::MAX),
            desktop_cursor_seq: AtomicU32::new(0),
            desktop_cursor_ms: AtomicU64::new(0),
            desktop_cursor_shape: RwLock::new(DesktopCursorShape::Default),
            desktop_cursor_shape_seq: AtomicU32::new(1),
            desktop_cursor_notify: Arc::new(tokio::sync::Notify::new()),
            desktop_viewer_caps: RwLock::new(HashMap::from([(0usize, default_viewer_caps)])),
            desktop_caps_reported: AtomicBool::new(false),
            desktop_caps_notify: Arc::new(tokio::sync::Notify::new()),
            client_host_uipi_capable: AtomicBool::new(false),
            client_uipi_last_check_ms: AtomicU64::new(0),
            client_uipi_last_notice_ms: AtomicU64::new(0),
            client_uipi_was_blocked: AtomicBool::new(false),
            host_uipi_last_notice_ms: AtomicU64::new(0),
        });

        let diag = engine.cached_platform_diagnostics();
        tracing::info!(target: "crosslink_audit", event = "permissions.initial", capture = diag.capture_ready,
            inject = diag.inject_ready, warnings = diag.warnings.len());
        engine.push_log("engine.ready", "info", "CrossLink KVM 引擎初始化完成");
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

        #[cfg(not(target_os = "macos"))]
        self.install_standalone_hotkey();

        let startup = self.clone();
        tokio::spawn(async move {
            #[cfg(not(target_os = "macos"))]
            startup.try_restore().await;
            #[cfg(target_os = "macos")]
            startup.watch_macos_permissions().await;
        });

        // Broadcast snapshots only when LAN discovery changes.
        let eng = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3));
            let mut last_disc_sig: Vec<(String, String, u16, DeviceRole)> = Vec::new();
            loop {
                ticker.tick().await;
                let disc_opt = eng.discovery.read().as_ref().map(|d| d.peers_handle());
                let cur_sig: Vec<(String, String, u16, DeviceRole)> = match disc_opt {
                    Some(fut) => {
                        let mut v: Vec<_> = fut
                            .await
                            .into_iter()
                            .map(|p| (p.beacon.device_id, p.ip.to_string(), p.beacon.port, p.beacon.role))
                            .collect();
                        v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
                        v
                    }
                    None => Vec::new(),
                };
                for peer in cur_sig.iter().filter(|p| !last_disc_sig.contains(p)) {
                    tracing::info!(target: "crosslink_audit", event = "discovery.found", peer = audit::id(&peer.0), role = ?peer.3);
                }
                for peer in last_disc_sig.iter().filter(|p| !cur_sig.contains(p)) {
                    tracing::info!(target: "crosslink_audit", event = "discovery.lost", peer = audit::id(&peer.0));
                }
                if cur_sig != last_disc_sig {
                    last_disc_sig = cur_sig;
                    eng.emit_snapshot().await;
                }
            }
        });
    }

    fn install_standalone_hotkey(self: &Arc<Self>) {
        let spec = parse_hotkey_string(&self.inner.read().config.snip_hotkey);
        let runtime = tokio::runtime::Handle::current();
        let weak = Arc::downgrade(self);
        let watcher = StandaloneHotkeyWatcher::start(spec, move || {
            if let Some(engine) = weak.upgrade() {
                tracing::info!(target: "crosslink_audit", event = "hotkey.snip");
                runtime.spawn(async move { engine.trigger_snip().await });
            }
        });
        watcher.set_suspended(self.local_role() == DeviceRole::Host);
        *self.standalone_hotkey.write() = Some(watcher);
    }

    fn cached_lan_ip(&self) -> String {
        {
            let r = self.cached_local_ip.read();
            if r.0.elapsed() < Duration::from_secs(10) {
                return r.1.clone();
            }
        }
        let ip = local_lan_ipv4();
        *self.cached_local_ip.write() = (Instant::now(), ip.clone());
        ip
    }

    fn cached_platform_diagnostics(&self) -> PlatformDiagnostics {
        {
            let r = self.cached_diagnostics.read();
            if r.0.elapsed() < Duration::from_secs(2) {
                return r.1.clone();
            }
        }
        let diag = check_platform_diagnostics();
        *self.cached_diagnostics.write() = (Instant::now(), diag.clone());
        diag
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

        let local_ip = self.cached_lan_ip();
        let diagnostics = self.cached_platform_diagnostics();
        let g = self.inner.read();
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
                let profile = g.config.profile_for(&p.identity.device_id, p.identity.os);
                ConnectedPeerInfo {
                    device_id: p.identity.device_id.clone(),
                    device_name: p.identity.device_name.clone(),
                    os: p.identity.os,
                    ip: p.ip.clone(),
                    fingerprint: p.identity.fingerprint.clone(),
                    mac_address: p.mac_address.clone(),
                    screen: p.screen.clone(),
                    grid_pos,
                    rtt_ms: p.rtt_ms,
                    has_bulk_channel: p.bulk_tx.is_some(),
                    udp_fast_lane_active: p
                        .udp_peer
                        .as_ref()
                        .map(|u| u.is_active())
                        .unwrap_or(false),
                    virtual_display_supported: p.virtual_display_supported,
                    screen_streaming: p.screen_streaming,
                    desktop_status: p.desktop_status,
                    inject_ready: p.inject_ready == Some(true),
                    profile,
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
                target_kind: d.target_kind,
                target_label: d.target_label.clone(),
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
                    target_kind: Some(d.target.kind),
                    target_label: Some(d.target.display_label.clone()),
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

        let mut transfers: Vec<TransferProgress> = Vec::with_capacity(g.transfer_order.len());
        for tid in g.transfer_order.iter().rev() {
            if let Some(tr) = g.transfers.get(tid) {
                transfers.push(tr.clone());
            }
        }

        EngineSnapshot {
            role: g.role,
            paused: g.paused,
            local_device_id: g.config.device_id.clone(),
            local_device_name: g.config.device_name.clone(),
            local_os: OsKind::current(),
            local_ip,
            local_mac_address: g.local_mac_address.clone(),
            local_fingerprint: g.local_fingerprint.clone(),
            local_screen: g.local_screen.clone(),
            local_virtual_display_supported: is_virtual_display_supported(),
            active_focus_device_id: active_id,
            active_focus_device_name: active_name,
            client_connected_host: g.client_connected_host.clone(),
            client_status_message: g.client_status_message.clone(),
            desktop_status: g.desktop_status(),
            desktop_virtual: g.sender.outputs.iter().any(|o| o.virtual_display),
            desktop_allowed: g.sender.allowed,
            desktop_auto_allowed: g
                .client_host_device_id
                .as_deref()
                .is_some_and(|id| g.config.is_desktop_auto_allowed(id)),
            grant_id: g.grant_id.clone(),
            udp_fast_lane_active,
            sidecar_active_peer_id: g.sidecar_active_peer_id.clone(),
            sidecar_is_virtual: g.sidecar_is_virtual,
            active_file_drag,
            peers,
            topology_devices,
            discovered,
            transfers,
            clipboard_history: g.clipboard_history.iter().cloned().collect(),
            vault_items: g.vault.list_sorted(),
            logs: g.logs.iter().cloned().collect(),
            diagnostics,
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
        let local_ip = self.cached_lan_ip();
        let (msg, senders) = {
            let g = self.inner.read();
            if g.role != DeviceRole::Host || g.peers.is_empty() {
                return;
            }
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

    /// Coalesced snapshot emitter (max ~9 Hz) so rapid state bursts never flood Tauri WebView IPC.
    pub async fn emit_snapshot(self: &Arc<Self>) {
        const MIN_INTERVAL_MS: u64 = 110;
        let now = now_epoch_ms();
        let last = self.last_snapshot_emit_ms.load(Ordering::Acquire);
        if now.saturating_sub(last) < MIN_INTERVAL_MS {
            if !self.snapshot_pending.swap(true, Ordering::AcqRel) {
                let eng = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(MIN_INTERVAL_MS)).await;
                    if eng.snapshot_pending.swap(false, Ordering::AcqRel) {
                        eng.last_snapshot_emit_ms
                            .store(now_epoch_ms(), Ordering::Release);
                        let snap = eng.snapshot().await;
                        let _ = eng.events_tx.send(EngineEvent::Snapshot(snap));
                    }
                });
            }
            return;
        }
        self.last_snapshot_emit_ms.store(now, Ordering::Release);
        self.snapshot_pending.store(false, Ordering::Release);
        let snap = self.snapshot().await;
        let _ = self.events_tx.send(EngineEvent::Snapshot(snap));
    }

    #[track_caller]
    fn push_log(&self, event: &'static str, level: &str, msg: impl Into<String>) {
        let message = msg.into();
        let source = std::panic::Location::caller().line();
        match level {
            "error" => tracing::error!(target: "crosslink_audit", event, source, reason = audit::reason(&message)),
            "warn" => tracing::warn!(target: "crosslink_audit", event, source, reason = audit::reason(&message)),
            _ => tracing::info!(target: "crosslink_audit", event, source),
        }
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

    /// Synchronize each peer's `UdpPeerHandle::focused` flag with `active_target` and `paused`,
    /// firing an immediate anti-DTIM UDP micro-ping upon entering a peer so Apple Silicon Wi-Fi
    /// wakes out of 802.11 power-save before the first mouse frames arrive.
    fn sync_udp_focus_locked(g: &RuntimeInner) {
        let focused_id = match &g.active_target {
            ActiveTarget::Remote { device_id, .. } if !g.paused => Some(device_id.as_str()),
            _ => None,
        };
        for (id, peer) in &g.peers {
            if let Some(ref udp) = peer.udp_peer {
                let want = focused_id == Some(id.as_str());
                let prev = udp.is_focused();
                udp.set_focused(want);
                if want && !prev {
                    let _ = udp.send_ping();
                }
            }
        }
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

    fn emit_overlay(&self, effect: OverlayEffectEvent) {
        if let OverlayEffectEvent::EdgePortal { edge, incoming, .. } = &effect {
            tracing::debug!(target: "crosslink_audit", event = "focus.portal", edge = ?edge, incoming = *incoming);
        }
        if self.inner.read().config.overlay_effects_enabled {
            let _ = self.events_tx.send(EngineEvent::OverlayEffect(effect));
        }
    }

    /// Always deliver critical safety / Windows UIPI alerts even if decorative overlay effects are disabled.
    fn emit_alert_overlay(&self, effect: OverlayEffectEvent) {
        let _ = self.events_tx.send(EngineEvent::OverlayEffect(effect));
    }

    fn emit_ui_action(&self, action: UiActionEvent) {
        let _ = self.events_tx.send(EngineEvent::UiAction(action));
    }

    /// Tear down live resources without changing the user's saved role.
    async fn stop_runtime(self: &Arc<Self>) {
        self.paused_atomic.store(true, Ordering::Release);
        self.join_session().await;
        self.carrying_pin_active.store(false, Ordering::Release);
        self.remote_left_down.store(false, Ordering::Release);
        self.bump_hot_version();
        if let Some(w) = self.standalone_hotkey.read().as_ref() {
            w.set_suspended(false);
        }
        if let Some(w) = self.client_file_drag_watcher.write().take() {
            w.stop();
        }
        *self.client_injector.write() = None;
        *self.host_injector.write() = None;
        if let Some(u) = self.client_udp_handle.write().take() {
            u.stop();
        }
        if let Some(s) = self.screen_streamer.write().take() {
            s.stop();
        }
        if let Some(s) = self.sidecar_streamer.write().take() {
            s.stop();
        }
        *self.virtual_display.write() = None;
        self.emit_ui_action(UiActionEvent::CloseSidecar);
        {
            let mut g = self.inner.write();
            g.close_view();
            g.blocked_edge = None;
            g.sender = desktop::Sender::default();
            g.grant_id.clear();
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
            g.carrying_pin = None;
            g.sidecar_active_peer_id = None;
            g.sidecar_is_virtual = false;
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
        self.paused_atomic.store(false, Ordering::Release);
        self.refresh_beacon();
        self.push_log("session.stop", "info", "已停止共享会话");
        self.emit_snapshot().await;
    }

    /// Start Host (主控端) mode: listen for encrypted client connections & capture local input edges.
    async fn run_host(self: &Arc<Self>, paused: bool) -> Result<(), String> {

        let (port, snip_hotkey_str) = {
            let g = self.inner.read();
            (g.config.port, g.config.snip_hotkey.clone())
        };
        #[cfg(not(test))]
        use crosslink_input::start_capture;
        #[cfg(test)]
        use recovery_tests::start_capture;
        let bind_ip = if cfg!(test) { "127.0.0.1" } else { "0.0.0.0" };
        let listener = TcpListener::bind((bind_ip, port))
            .await
            .map_err(|e| format!("无法监听端口 {port}: {e}"))?;

        if let Some(w) = self.standalone_hotkey.read().as_ref() {
            w.set_suspended(true);
        }
        let (capture_handle, event_rx) = match start_capture() {
            Ok(pair) => pair,
            Err(e) => {
                if let Some(w) = self.standalone_hotkey.read().as_ref() {
                    w.set_suspended(false);
                }
                return Err(format!("无法启动本机输入捕获: {e}"));
            }
        };
        tracing::info!(target: "crosslink_audit", event = "input.capture_started", port);
        capture_handle.set_snip_hotkey(parse_hotkey_string(&snip_hotkey_str));
        let capture_arc = Arc::new(capture_handle);

        // Optional local injector on Host so Sidecar remote inputs & Vault auto-paste work seamlessly.
        if let Ok(inj) = create_injector().inspect_err(|error| {
            tracing::warn!(target: "crosslink_audit", event = "input.injector_failed", error = %error);
        }) {
            *self.host_injector.write() = Some(Arc::new(inj));
        }

        // Bind the encrypted UDP mouse fast lane.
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
                eng.push_log("udp.active",
                    "info",
                    format!("已激活与 {peer_name} 的加密 UDP 超低延迟快车道"),
                );
                eng.emit_snapshot().await;
            });
        }) {
            Ok(h) => Some(Arc::new(h)),
            Err(err) => {
                self.push_log("udp.fallback",
                    "warn",
                    format!("UDP 快车道绑定端口 {port} 失败（将自动使用 TCP 传输）: {err}"),
                );
                None
            }
        };

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let local_screen = get_screen_info();

        self.paused_atomic.store(paused, Ordering::Release);
        self.bump_hot_version();
        {
            let mut g = self.inner.write();
            g.role = DeviceRole::Host;
            g.paused = paused;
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
            self.save_session(&mut g.config, DeviceRole::Host, paused)?;
        }
        self.sync_connected_edges();
        self.refresh_beacon();
        self.push_log("host.started",
            "info",
            format!("已启动主控模式（端口 {port}，含加密 UDP 快车道与跨屏文件拖拽）"),
        );
        self.emit_snapshot().await;

        // 1. Spawn TCP listener loop
        let engine_net = self.clone();
        let mut net_shutdown = shutdown_rx.clone();
        let listener_task = tokio::spawn(async move {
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
                                let mut stop = net_shutdown.clone();
                                tokio::spawn(async move {
                                    tokio::select! {
                                        biased;
                                        _ = stop.changed() => (),
                                        _ = eng.handle_incoming_connection(stream, peer_addr) => (),
                                    }
                                });
                            }
                            Err(err) => {
                                engine_net.push_log("tcp.accept_failed", "error", format!("TCP accept 错误: {err}"));
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                        }
                    }
                }
            }
        });

        self.inner.write().session_task = Some(listener_task);

        // 2. Spawn native capture consumer & adaptive 250Hz micro-coalescing edge-crossing router
        let engine_cap = self.clone();
        let cap_shutdown = shutdown_rx;
        let rt_handle = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("crosslink-host-router".to_string())
            .spawn(move || {
                let _timer_guard = HighResTimerGuard::acquire();
                let mut edge_dwell: Option<(Edge, Instant)> = None;
                let mut edge_push_px: i32 = 0;
                let mut last_local_pos: (i32, i32) = (0, 0);
                let mut last_fs_check: (Instant, bool) = (Instant::now() - Duration::from_secs(10), false);
                let mut last_switch_time = Instant::now() - Duration::from_secs(5);
                let mut hot_remote: Option<HotRemoteState> = None;
                let mut pending_mouse: Option<(i32, i32)> = None;
                let mut pending_native_move: Option<(i32, i32, i32, i32)> = None;
                let mut last_mouse_send = Instant::now() - Duration::from_secs(1);

                loop {
                    if *cap_shutdown.borrow() {
                        break;
                    }

                    // Adaptive micro-coalescer:
                    // - Native hardware-cursor headless mode: 2ms (500Hz) latest-position coalescing
                    //   with 0ms added latency on first motion (local hardware cursor is 0ms).
                    // - Standard remote mode: 4ms (250Hz) delta coalescing to avoid Wi-Fi saturation.
                    // - Any click/key/wheel/edge event flushes pending motion immediately first.
                    let wait = if pending_native_move.is_some() {
                        HEADLESS_NATIVE_COALESCE_WINDOW.saturating_sub(last_mouse_send.elapsed())
                    } else if pending_mouse.is_some() {
                        MOUSE_COALESCE_WINDOW.saturating_sub(last_mouse_send.elapsed())
                    } else if engine_cap.desktop_viewer_pending.load(Ordering::Relaxed) {
                        Duration::from_millis(4)
                    } else if edge_dwell.is_some() {
                        Duration::from_millis(12)
                    } else {
                        Duration::from_millis(25)
                    };

                    let incoming =
                        if wait.is_zero() && (pending_mouse.is_some() || pending_native_move.is_some())
                        {
                            None
                        } else {
                            match event_rx.recv_timeout(wait) {
                                Ok(e) => Some(e),
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        };

                    if engine_cap.expire_view() {
                        let engine = engine_cap.clone();
                        rt_handle.spawn(async move { engine.emit_snapshot().await });
                        edge_dwell = None;
                        hot_remote = None;
                        pending_native_move = None;
                        continue;
                    }
                    // Auto-complete edge dwell even when cursor stops moving right at the screen
                    // boundary (common on MacBook Trackpads with inertia stopping at the edge).
                    if incoming.is_none()
                        && pending_mouse.is_none()
                        && pending_native_move.is_none()
                        && edge_dwell.is_some()
                        && !capture_arc.is_remote_captured()
                    {
                        let (lx, ly) = last_local_pos;
                        engine_cap.process_host_captured_event(
                            CapturedEvent::LocalMouseMove { x: lx, y: ly },
                            &capture_arc,
                            &mut edge_dwell,
                            &mut edge_push_px,
                            &mut last_local_pos,
                            &mut last_fs_check,
                            &mut last_switch_time,
                            &mut hot_remote,
                            &rt_handle,
                        );
                        continue;
                    }

                    let mut follow_up: Option<CapturedEvent> = None;
                    match incoming {
                        Some(CapturedEvent::HeadlessNativeMove {
                            mut x,
                            mut y,
                            mut push_x,
                            mut push_y,
                        }) => {
                            while let Ok(next) = event_rx.try_recv() {
                                match next {
                                    CapturedEvent::HeadlessNativeMove {
                                        x: nx,
                                        y: ny,
                                        push_x: npx,
                                        push_y: npy,
                                    } => {
                                        x = nx;
                                        y = ny;
                                        push_x = npx;
                                        push_y = npy;
                                    }
                                    other => {
                                        follow_up = Some(other);
                                        break;
                                    }
                                }
                            }
                            pending_native_move = Some((x, y, push_x, push_y));
                        }
                        Some(CapturedEvent::RemoteInput(InputEvent::MouseMoveRel { dx, dy })) => {
                            let (acc_x, acc_y) = pending_mouse.unwrap_or((0, 0));
                            let mut tx = acc_x + dx;
                            let mut ty = acc_y + dy;
                            while let Ok(next) = event_rx.try_recv() {
                                match next {
                                    CapturedEvent::RemoteInput(InputEvent::MouseMoveRel {
                                        dx: ndx,
                                        dy: ndy,
                                    }) => {
                                        tx += ndx;
                                        ty += ndy;
                                    }
                                    other => {
                                        follow_up = Some(other);
                                        break;
                                    }
                                }
                            }
                            pending_mouse = Some((tx, ty));
                        }
                        Some(other) => {
                            follow_up = Some(other);
                        }
                        None => {}
                    }

                    if let Some((x, y, push_x, push_y)) = pending_native_move {
                        let force_exit_check = push_x.abs() >= HEADLESS_NATIVE_EXIT_PUSH_PX
                            || push_y.abs() >= HEADLESS_NATIVE_EXIT_PUSH_PX;
                        if follow_up.is_some()
                            || force_exit_check
                            || last_mouse_send.elapsed() >= HEADLESS_NATIVE_COALESCE_WINDOW
                        {
                            pending_native_move = None;
                            last_mouse_send = Instant::now();
                            engine_cap.process_host_captured_event(
                                CapturedEvent::HeadlessNativeMove {
                                    x,
                                    y,
                                    push_x,
                                    push_y,
                                },
                                &capture_arc,
                                &mut edge_dwell,
                                &mut edge_push_px,
                                &mut last_local_pos,
                                &mut last_fs_check,
                                &mut last_switch_time,
                                &mut hot_remote,
                                &rt_handle,
                            );
                        }
                    }

                    if let Some((dx, dy)) = pending_mouse {
                        if follow_up.is_some() || last_mouse_send.elapsed() >= MOUSE_COALESCE_WINDOW {
                            pending_mouse = None;
                            if dx != 0 || dy != 0 {
                                last_mouse_send = Instant::now();
                                engine_cap.process_host_captured_event(
                                    CapturedEvent::RemoteInput(InputEvent::MouseMoveRel { dx, dy }),
                                    &capture_arc,
                                    &mut edge_dwell,
                                    &mut edge_push_px,
                                    &mut last_local_pos,
                                    &mut last_fs_check,
                                    &mut last_switch_time,
                                    &mut hot_remote,
                                    &rt_handle,
                                );
                            }
                        }
                    }

                    if let Some(evt) = follow_up {
                        engine_cap.process_host_captured_event(
                            evt,
                            &capture_arc,
                            &mut edge_dwell,
                            &mut edge_push_px,
                            &mut last_local_pos,
                            &mut last_fs_check,
                            &mut last_switch_time,
                            &mut hot_remote,
                            &rt_handle,
                        );
                    }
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
        let started = Instant::now();
        tracing::debug!(target: "crosslink_audit", event = "handshake.accept");
        let (server_id, server_screen, pin) = self.local_identity();
        let conn = match accept_handshake(stream, peer_addr, server_id, server_screen, &pin).await {
            Ok(c) => c,
            Err(err) => {
                self.push_log("handshake.failed", "warn", format!("来自 {peer_addr} 的连接握手失败: {err}"));
                self.emit_snapshot().await;
                return;
            }
        };

        let peer_id = conn.peer_identity.device_id.clone();
        let peer_name = conn.peer_identity.device_name.clone();

        tracing::info!(target: "crosslink_audit", event = "handshake.accepted", kind = ?conn.channel,
            peer = audit::id(&peer_id), elapsed_ms = started.elapsed().as_millis() as u64);
        match conn.channel {
            ChannelKind::Desktop => self.receive_desktop(conn).await,
            ChannelKind::ControlInput => {
                let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlMessage>(1024);
                let (peer_shutdown_tx, mut peer_shutdown_rx) = watch::channel(false);
                let fresh_host_screen = get_screen_info();

                let (local_mac, udp_peer_for_ping) = {
                    let mut g = self.inner.write();
                    if g.role != DeviceRole::Host {
                        return;
                    }
                    g.local_screen = fresh_host_screen.clone();
                    g.topology.update_host_screen(fresh_host_screen);
                    let saved = g.config.peer_positions.get(&peer_id).copied();
                    let assigned =
                        g.topology
                            .upsert_client(peer_id.clone(), conn.peer_screen.clone(), saved);
                    g.config.peer_positions.insert(peer_id.clone(), assigned);
                    let _ = g.config.save_to(&self.config_file);

                    let udp_peer = g
                        .udp_host
                        .as_ref()
                        .map(|h| h.register_peer(peer_id.clone(), conn.udp_keys));

                    if g.viewer.as_ref().is_some_and(|v| v.peer == peer_id) {
                        self.recover_view(&mut g);
                    }
                    g.desktop_multi_fallback_until.remove(&peer_id);
                    if let Some(old) = g.peers.remove(&peer_id) {
                        if let (Some(ref h), Some(ref u)) = (&g.udp_host, &old.udp_peer) {
                            h.unregister_peer(&u.token);
                        }
                        let _ = old.shutdown_tx.send(true);
                    }
                    let local_mac = g.local_mac_address.clone();
                    g.peers.insert(
                        peer_id.clone(),
                        PeerHandle {
                            identity: conn.peer_identity.clone(),
                            ip: peer_addr.ip().to_string(),
                            mac_address: None,
                            virtual_display_supported: false,
                            screen_streaming: false,
                            desktop_capable: conn.desktop_capable,
                            desktop_v5_capable: conn.desktop_v5_capable,
                            udp_mouse_abs_capable: conn.desktop_v4_capable,
                            desktop_status: DesktopStatus::Unsupported,
                            inject_ready: (conn.peer_identity.os != OsKind::MacOS).then_some(true),
                            screen: conn.peer_screen.clone(),
                            rtt_ms: None,
                            control_tx: ctrl_tx.clone(),
                            bulk_tx: None,
                            udp_peer: udp_peer.clone(),
                            shutdown_tx: peer_shutdown_tx,
                        },
                    );
                    (local_mac, udp_peer)
                };
                if ctrl_tx.try_send(ControlMessage::PeerInfo {
                    mac_address: local_mac,
                    reserved: false,
                    virtual_display_supported: is_virtual_display_supported(),
                }).is_err() {
                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                }
                self.bump_hot_version();
                self.sync_connected_edges();

                self.push_log("peer.connected",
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
                let write_peer = peer_id.clone();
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
                            ControlMessage::Input(InputEvent::MouseMoveAbs {
                                mut norm_x,
                                mut norm_y,
                            }) => {
                                // Coalesce consecutive absolute moves so TCP never queues stale
                                // pointer positions behind transient LAN/Wi-Fi jitter.
                                while let Ok(next) = ctrl_rx.try_recv() {
                                    match next {
                                        ControlMessage::Input(InputEvent::MouseMoveAbs {
                                            norm_x: nx,
                                            norm_y: ny,
                                        }) => {
                                            norm_x = nx;
                                            norm_y = ny;
                                        }
                                        other => {
                                            pending = Some(other);
                                            break;
                                        }
                                    }
                                }
                                ControlMessage::Input(InputEvent::MouseMoveAbs { norm_x, norm_y })
                            }
                            other => other,
                        };

                        audit::control(&to_send, "send", &write_peer);
                        if let Err(error) = writer.send(&to_send).await {
                            tracing::warn!(target: "crosslink_audit", event = "control.send_failed", error = %error);
                            break;
                        }
                    }
                });

                // Active UDP micro-ping & anti-DTIM Wi-Fi keepalive task:
                // - When UDP Fast-Lane is active: sends a 41B WMM AC_VO micro-ping every 90ms while
                //   focused on this peer (prevents macOS Apple Silicon Wi-Fi 100-200ms DTIM sleep!)
                //   and every 1200ms while idle, reporting true wire-level UDP RTT.
                // - When UDP is unavailable (firewall fallback): falls back to 2s TCP Ping/Pong.
                let ping_tx = ctrl_tx.clone();
                let mut p_shutdown = peer_shutdown_rx.clone();
                let ping_eng = self.clone();
                let ping_peer_id = peer_id.clone();
                let ping_udp = udp_peer_for_ping;
                tokio::spawn(async move {
                    let mut last_tcp_ping = Instant::now() - Duration::from_secs(10);
                    let mut last_rtt_sync = Instant::now() - Duration::from_secs(10);
                    let mut last_sample = Instant::now() - Duration::from_secs(30);
                    let mut last_active = None;
                    loop {
                        let udp_active = ping_udp
                            .as_ref()
                            .map(|u| u.is_active())
                            .unwrap_or(false);
                        if last_active != Some(udp_active) {
                            tracing::info!(target: "crosslink_audit", event = "network.channel",
                                peer = audit::id(&ping_peer_id), udp_active);
                            last_active = Some(udp_active);
                        }
                        let step = if udp_active {
                            let u = ping_udp.as_ref().unwrap();
                            let _ = u.send_ping();
                            if last_rtt_sync.elapsed() >= Duration::from_secs(1) {
                                last_rtt_sync = Instant::now();
                                if let Some(udp_rtt) = u.rtt_ms() {
                                    if last_sample.elapsed() >= Duration::from_secs(30) {
                                        tracing::debug!(target: "crosslink_audit", event = "udp.rtt", peer = audit::id(&ping_peer_id), rtt_ms = udp_rtt);
                                        last_sample = Instant::now();
                                    }
                                    let changed = {
                                        let mut g = ping_eng.inner.write();
                                        if let Some(p) = g.peers.get_mut(&ping_peer_id) {
                                            let prev = p.rtt_ms;
                                            p.rtt_ms = Some(udp_rtt);
                                            prev.map(|old| old.abs_diff(udp_rtt) >= 2)
                                                .unwrap_or(true)
                                        } else {
                                            false
                                        }
                                    };
                                    if changed {
                                        ping_eng.emit_snapshot().await;
                                    }
                                }
                            }
                            if last_tcp_ping.elapsed() >= Duration::from_secs(5) {
                                last_tcp_ping = Instant::now();
                                if ping_tx
                                    .try_send(ControlMessage::Ping {
                                        timestamp_ms: now_epoch_ms(),
                                    })
                                    .is_err()
                                    && ping_tx.is_closed()
                                {
                                    break;
                                }
                            }
                            if u.is_focused() {
                                Duration::from_millis(90)
                            } else {
                                Duration::from_millis(1200)
                            }
                        } else {
                            last_tcp_ping = Instant::now();
                            if ping_tx
                                .send(ControlMessage::Ping {
                                    timestamp_ms: now_epoch_ms(),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                            Duration::from_secs(2)
                        };

                        tokio::select! {
                            _ = p_shutdown.changed() => {
                                if *p_shutdown.borrow() { break; }
                            }
                            _ = tokio::time::sleep(step) => {}
                        }
                    }
                });

                // Zero-HoL Reader loop: fast-path messages run synchronously; heavy/blocking messages spawn.
                let mut reader = conn.reader;
                loop {
                    tokio::select! {
                        _ = peer_shutdown_rx.changed() => {
                            if *peer_shutdown_rx.borrow() { break; }
                        }
                        res = reader.recv::<ControlMessage>() => {
                            match res {
                                Ok(msg) => {
                                    self.dispatch_host_incoming_control(&peer_id, &peer_name, msg, &ctrl_tx);
                                }
                                Err(error) => {
                                    tracing::warn!(target: "crosslink_audit", event = "control.receive_failed", error = %error);
                                    break;
                                }
                            }
                        }
                    }
                }

                // Cleanup on disconnect
                self.remove_peer_and_recover_focus(&peer_id, &peer_name, Some(&ctrl_tx))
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
                self.push_log("bulk.ready", "info", format!("文件传输通道已就绪: {peer_name}"));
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
                            BulkSendJob::ScreenFrame {
                                device_id,
                                monitor_index,
                                width,
                                height,
                                quality,
                                jpeg_bytes,
                            } => {
                                send_screen_frame_bulk(
                                    &mut bulk_writer,
                                    device_id,
                                    monitor_index,
                                    width,
                                    height,
                                    quality,
                                    jpeg_bytes,
                                )
                                .await
                            }
                            BulkSendJob::PinImage {
                                pin_id,
                                target_device_id,
                                origin_device_name,
                                logical_width,
                                logical_height,
                                scale,
                                opacity,
                                entry_edge,
                                normalized_pos,
                                carry_mode,
                                png_bytes,
                            } => {
                                send_pin_image_bulk(
                                    &mut bulk_writer,
                                    pin_id,
                                    target_device_id,
                                    origin_device_name,
                                    logical_width,
                                    logical_height,
                                    scale,
                                    opacity,
                                    entry_edge,
                                    normalized_pos,
                                    carry_mode,
                                    png_bytes,
                                )
                                .await
                            }
                        };
                        if let Err(err) = res {
                            eng_send.push_log("bulk.send_failed", "error", format!("向 {peer_name_send} 传输 Bulk 数据失败: {err}"));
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
                            transfer_id,
                            saved_paths,
                            drop_behavior,
                        }) => match drop_behavior {
                            FileDropBehavior::CrossScreenDrop => {
                                self.on_cross_screen_drag_files_ready(
                                    transfer_id,
                                    dest_dir,
                                    saved_paths,
                                )
                                .await;
                            }
                            FileDropBehavior::SetClipboard => {
                                self.push_log("files.received",
                                    "info",
                                    format!("已接收来自 {peer_name} 的 {} 个文件", saved_paths.len()),
                                );
                                if !saved_paths.is_empty() {
                                    if let Err(error) = self.clipboard.write_remote_files(&saved_paths) {
                                        tracing::warn!(target: "crosslink_audit", event = "clipboard.files_failed", error = %error);
                                    }
                                }
                                self.emit_snapshot().await;
                            }
                            FileDropBehavior::SaveOnly => {
                                self.push_log("files.received",
                                    "info",
                                    format!("已接收来自 {peer_name} 的 {} 个文件", saved_paths.len()),
                                );
                                self.emit_snapshot().await;
                            }
                        },
                        Ok(BulkReceivedItem::ClipboardImage {
                            origin_device_id,
                            content_hash,
                            width,
                            height,
                            png_bytes,
                        }) => {
                            if self.paused_atomic.load(Ordering::Acquire) {
                                continue;
                            }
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
                                    if let Err(error) = tx
                                        .send(BulkSendJob::ClipboardImage {
                                            origin_device_id: origin_device_id.clone(),
                                            content_hash,
                                            width,
                                            height,
                                            png_bytes: png_bytes.clone(),
                                        })
                                        .await {
                                        tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                                    }
                                } else {
                                    if let Err(error) = ctx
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
                                        .await {
                                        tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                                    }
                                }
                            }
                        }
                        Ok(BulkReceivedItem::ScreenFrame {
                            device_id,
                            monitor_index,
                            width,
                            height,
                            quality,
                            jpeg_bytes,
                        }) => {
                            let data_url =
                                format!("data:image/jpeg;base64,{}", BASE64.encode(&jpeg_bytes));
                            let _ = self.events_tx.send(EngineEvent::ScreenFrame(ScreenFrameEvent {
                                device_id,
                                monitor_index,
                                width,
                                height,
                                quality,
                                data_url,
                            }));
                        }
                        Ok(BulkReceivedItem::PinImage {
                            pin_id,
                            target_device_id,
                            origin_device_name,
                            logical_width,
                            logical_height,
                            scale,
                            opacity,
                            entry_edge,
                            normalized_pos,
                            carry_mode,
                            png_bytes,
                        }) => {
                            self.handle_host_received_pin(
                                &peer_id,
                                &peer_name,
                                pin_id,
                                target_device_id,
                                origin_device_name,
                                logical_width,
                                logical_height,
                                scale,
                                opacity,
                                entry_edge,
                                normalized_pos,
                                carry_mode,
                                png_bytes,
                            )
                            .await;
                        }
                        Err(error) => {
                            tracing::warn!(target: "crosslink_audit", event = "bulk.receive_failed", error = %error);
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Zero-HoL Host control dispatcher: handles latency-sensitive frames synchronously
    /// with 0 `.await`s and offloads heavy/I/O/snapshot messages to background Tokio tasks.
    fn dispatch_host_incoming_control(
        self: &Arc<Self>,
        peer_id: &str,
        peer_name: &str,
        msg: ControlMessage,
        source: &mpsc::Sender<ControlMessage>,
    ) {
        audit::control(&msg, "receive", peer_id);
        match msg {
            ControlMessage::DesktopStatus(status) => self.report_peer_status(peer_id, status, source),
            ControlMessage::Pong { timestamp_ms } => {
                let tcp_rtt = now_epoch_ms().saturating_sub(timestamp_ms);
                tracing::debug!(target: "crosslink_audit", event = "tcp.rtt", peer = audit::id(peer_id), rtt_ms = tcp_rtt);
                let changed = {
                    let mut g = self.inner.write();
                    if let Some(p) = g.peers.get_mut(peer_id) {
                        // Prefer wire-level UDP RTT whenever UDP Fast-Lane already has samples
                        // so transient TCP retransmissions never pollute displayed latency.
                        let has_udp_rtt = p
                            .udp_peer
                            .as_ref()
                            .and_then(|u| if u.is_active() { u.rtt_ms() } else { None })
                            .is_some();
                        if has_udp_rtt {
                            false
                        } else {
                            let prev = p.rtt_ms;
                            p.rtt_ms = Some(tcp_rtt);
                            prev.map(|old| old.abs_diff(tcp_rtt) >= 2).unwrap_or(true)
                        }
                    } else {
                        false
                    }
                };
                if changed {
                    let eng = self.clone();
                    tokio::spawn(async move {
                        eng.emit_snapshot().await;
                    });
                }
            }
            ControlMessage::SonarPing { norm_x, norm_y } => {
                let label = self.inner.read().config.device_name.clone();
                self.emit_overlay(OverlayEffectEvent::CursorSonar {
                    norm_x,
                    norm_y,
                    label,
                });
            }
            ControlMessage::SnipStart => {
                self.emit_ui_action(UiActionEvent::OpenSnip);
            }
            ControlMessage::PinCarryDrop { pin_id } => {
                self.emit_ui_action(UiActionEvent::PinCarryDropped { pin_id });
            }
            ControlMessage::FileDragStart {
                transfer_id,
                files,
                total_bytes,
                edge,
                normalized_pos,
            } => {
                self.handle_host_incoming_file_drag_start(
                    peer_id,
                    peer_name,
                    transfer_id,
                    files,
                    total_bytes,
                    edge,
                    normalized_pos,
                );
            }
            ControlMessage::SidecarInput {
                monitor_index,
                event,
            } => {
                if let Some(inj) = self.host_injector.read().clone() {
                    let mapped = self.map_sidecar_input_to_monitor(monitor_index, event);
                    if inj.inject(mapped, false).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                }
            }
            ControlMessage::PermissionStatus { inject_ready } => {
                self.peer_permission_changed(peer_id, peer_name, inject_ready, source);
            }
            ControlMessage::InputBlockedByUipi => {
                let is_active_peer = {
                    let g = self.inner.read();
                    let valid_source = g
                        .peers
                        .get(peer_id)
                        .is_some_and(|p| p.control_tx.same_channel(source));
                    let focused = matches!(
                        &g.active_target,
                        ActiveTarget::Remote { device_id, .. } if device_id == peer_id
                    );
                    let viewing = g.viewer.as_ref().is_some_and(|v| v.peer == peer_id);
                    valid_source && (focused || viewing)
                };
                if is_active_peer {
                    let now = now_epoch_ms();
                    let last = self.host_uipi_last_notice_ms.load(Ordering::Relaxed);
                    if now.saturating_sub(last) >= 5_000
                        && self
                            .host_uipi_last_notice_ms
                            .compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed)
                            .is_ok()
                    {
                        self.push_log(
                            "peer.uipi_blocked",
                            "warn",
                            format!(
                                "被控机 {peer_name} 当前前台窗口以管理员权限运行（如任务管理器），普通权限无法注入键鼠。请在 {peer_name} 上点击「以管理员身份重启」CrossLink。"
                            ),
                        );
                        self.emit_alert_overlay(OverlayEffectEvent::HandoffToast {
                            from_device: peer_name.to_string(),
                            kind: "远程管理员窗口保护".to_string(),
                            preview: format!(
                                "{peer_name} 前台为管理员窗口（如任务管理器），被控端普通权限无法注入键鼠；请在被控机点击「以管理员身份重启」，或按 Ctrl+Alt+Esc 返回"
                            ),
                        });
                    }
                }
            }
            ControlMessage::FileDragTargetUpdate {
                transfer_id,
                target,
            } => {
                let badge = {
                    let mut g = self.inner.write();
                    if let Some(ref mut d) = g.outgoing_file_drag {
                        if d.transfer_id == transfer_id {
                            d.target_kind = Some(target.kind);
                            d.target_label = Some(target.display_label.clone());
                            let pct = if d.total_bytes > 0 {
                                ((d.transferred_bytes * 100) / d.total_bytes).min(100) as u8
                            } else {
                                100
                            };
                            Some((
                                format!(
                                    "向 {} 拖入 {} 个文件 · {}",
                                    d.target_device_name, d.file_count, d.summary
                                ),
                                pct,
                                target.display_label,
                                target.kind,
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some((summary, progress_pct, target_label, target_kind)) = badge {
                    self.emit_overlay(OverlayEffectEvent::DragBadge {
                        visible: true,
                        summary,
                        progress_pct,
                        target_label: Some(target_label),
                        target_kind: Some(target_kind),
                    });
                    let eng = self.clone();
                    tokio::spawn(async move {
                        eng.emit_snapshot().await;
                    });
                }
            }
            ControlMessage::Disconnect { reason } => {
                self.push_log("peer.disconnect", "info", format!("{peer_name} 主动断开: {reason}"));
            }
            heavy => {
                let eng = self.clone();
                let pid = peer_id.to_string();
                let pname = peer_name.to_string();
                tokio::spawn(async move {
                    eng.handle_host_incoming_control_async(&pid, &pname, heavy)
                        .await;
                });
            }
        }
    }

    async fn handle_host_incoming_control_async(
        self: &Arc<Self>,
        peer_id: &str,
        peer_name: &str,
        msg: ControlMessage,
    ) {
        match msg {
            ControlMessage::ScreenUpdate(screen) => {
                {
                    let mut g = self.inner.write();
                    if g.viewer.as_ref().is_some_and(|v| v.peer == peer_id) {
                        self.recover_view(&mut g);
                    }
                    g.desktop_multi_fallback_until.remove(peer_id);
                    if let Some(p) = g.peers.get_mut(peer_id) {
                        p.screen = screen.clone();
                    }
                    g.topology.update_client_screen(peer_id, screen);
                }
                self.bump_hot_version();
                self.broadcast_topology_sync();
                self.emit_snapshot().await;
            }
            ControlMessage::ClipboardSync {
                seq,
                origin_device_id,
                content_hash,
                payload,
            } => {
                if self.paused_atomic.load(Ordering::Acquire) {
                    return;
                }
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
                    if let Err(error) = tx
                        .send(ControlMessage::ClipboardSync {
                            seq,
                            origin_device_id: origin_device_id.clone(),
                            content_hash,
                            payload: payload.clone(),
                        })
                        .await {
                        tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                    }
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
                    if let Err(error) = tx
                        .send(BulkSendJob::Files {
                            transfer_id,
                            entries,
                            drop_behavior: FileDropBehavior::SetClipboard,
                        })
                        .await {
                        tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                    }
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
            ControlMessage::PeerInfo {
                mac_address,
                reserved: _,
                virtual_display_supported,
            } => {
                {
                    let mut g = self.inner.write();
                    let mut remembered = None;
                    if let Some(p) = g.peers.get_mut(peer_id) {
                        p.mac_address = mac_address.clone();
                        p.virtual_display_supported = virtual_display_supported;
                        if let Some(mac) = mac_address {
                            remembered = Some(RememberedPeer {
                                device_id: p.identity.device_id.clone(),
                                device_name: p.identity.device_name.clone(),
                                os: p.identity.os,
                                last_ip: p.ip.clone(),
                                mac_address: mac,
                                last_seen: now_hms(),
                            });
                        }
                    }
                    if let Some(rem) = remembered {
                        g.config.upsert_remembered_peer(rem);
                        let _ = g.config.save_to(&self.config_file);
                    }
                }
                self.emit_snapshot().await;
            }
            ControlMessage::LockScreen => {
                self.push_log("lock.received", "warn", format!("收到来自 {peer_name} 的联动锁屏指令，立即锁定本机"));
                if let Err(error) = lock_workstation() {
                    tracing::warn!(target: "crosslink_audit", event = "lock.failed", error = %error);
                }
            }
            ControlMessage::HandoffOpen {
                kind,
                content,
                from_device,
            } => {
                self.handle_incoming_handoff(kind, content, from_device).await;
            }
            ControlMessage::FileDragDrop { transfer_id } => {
                // When Host took over focus during a Client -> Host drag, `ControlMessage::Leave`
                // releases Client's synthetic LButton and causes Client's watcher to send a
                // synthetic `FileDragDrop`. Ignore it while Host's physical LButton is still down
                // so Host drops at the exact target folder when the user actually releases!
                let ignore_synthetic = {
                    let g = self.inner.read();
                    g.incoming_file_drag
                        .as_ref()
                        .map(|d| d.transfer_id == transfer_id && d.watch_local_lbutton)
                        .unwrap_or(false)
                        && is_left_button_down()
                };
                if !ignore_synthetic {
                    let inj = self.host_injector.read().clone();
                    self.handle_incoming_file_drag_drop(transfer_id, inj).await;
                }
            }
            ControlMessage::FileDragCancel { transfer_id } => {
                self.handle_incoming_file_drag_cancel(transfer_id).await;
            }
            ControlMessage::FileDragResult {
                transfer_id,
                success,
                file_count,
                summary,
                target_kind,
                destination_label,
                destination_path,
                note,
            } => {
                {
                    let mut g = self.inner.write();
                    if g.outgoing_file_drag
                        .as_ref()
                        .map(|d| d.transfer_id == transfer_id)
                        .unwrap_or(false)
                    {
                        g.outgoing_file_drag = None;
                    }
                }
                self.emit_overlay(OverlayEffectEvent::DragBadge {
                    visible: false,
                    summary: String::new(),
                    progress_pct: 100,
                    target_label: None,
                    target_kind: None,
                });
                let title = if success {
                    match target_kind {
                        DropTargetKind::Directory => {
                            format!("已放入 {peer_name} 指定目录")
                        }
                        DropTargetKind::Desktop => format!("已放入 {peer_name} 桌面"),
                        DropTargetKind::AppWindow => format!("已粘贴至 {peer_name} 目标窗口"),
                        DropTargetKind::ReceiveDir => format!("已发送至 {peer_name} 接收目录"),
                    }
                } else {
                    format!("已安全备份至 {peer_name}")
                };
                let subtitle = if let Some(ref extra) = note {
                    format!("{file_count} 项 ({summary}) · {extra}")
                } else {
                    format!("{file_count} 项 ({summary}) → {destination_label}")
                };
                self.emit_overlay(OverlayEffectEvent::DragDropResult {
                    success,
                    norm_x: None,
                    norm_y: None,
                    title: title.clone(),
                    subtitle: subtitle.clone(),
                    destination_path: destination_path.clone(),
                    target_kind,
                });
                self.push_log("drag.result",
                    if success { "info" } else { "warn" },
                    format!("{title}：{subtitle}"),
                );
                self.emit_snapshot().await;
            }
            _ => {}
        }
    }

    async fn remove_peer_and_recover_focus(
        self: &Arc<Self>,
        peer_id: &str,
        peer_name: &str,
        source: Option<&mpsc::Sender<ControlMessage>>,
    ) {
        let mut need_recover = false;
        let (cap_opt, screen) = {
            let mut g = self.inner.write();
            // An older connection may finish after a restarted peer has rejoined.
            if let Some(tx) = source {
                if !g.peers.get(peer_id).is_some_and(|p| p.control_tx.same_channel(tx)) {
                    return;
                }
            }
            if g.viewer.as_ref().is_some_and(|v| v.peer == peer_id) {
                g.close_view();
            }
            g.desktop_multi_fallback_until.remove(peer_id);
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
            Self::sync_udp_focus_locked(&g);
            (g.capture_handle.clone(), g.local_screen.clone())
        };
        let was_sidecar = self
            .inner
            .read()
            .sidecar_active_peer_id
            .as_deref()
            == Some(peer_id);
        if was_sidecar {
            self.stop_sidecar().await;
        }
        self.bump_hot_version();
        self.sync_connected_edges();

        if need_recover {
            if let Some(cap) = cap_opt {
                let cx = screen.virtual_x + screen.virtual_width / 2;
                let cy = screen.virtual_y + screen.virtual_height / 2;
                cap.exit_remote_mode(cx, cy);
            }
            self.push_log("focus.recovered", "warn", format!("{peer_name} 断开，焦点已自动安全切回本机"));
        } else {
            self.push_log("peer.disconnected", "info", format!("设备已断开: {peer_name}"));
        }
        self.broadcast_topology_sync();
        self.emit_snapshot().await;
    }

    fn process_host_captured_event(
        self: &Arc<Self>,
        evt: CapturedEvent,
        capture: &Arc<Box<dyn InputCaptureHandle>>,
        edge_dwell: &mut Option<(Edge, Instant)>,
        edge_push_px: &mut i32,
        last_local_pos: &mut (i32, i32),
        last_fs_check: &mut (Instant, bool),
        last_switch_time: &mut Instant,
        hot_remote: &mut Option<HotRemoteState>,
        rt: &tokio::runtime::Handle,
    ) {
        tracing::trace!(target: "crosslink_count", input_captured = 1u64);
        match evt {
            CapturedEvent::ScreenChanged => {
                let fresh = get_screen_info();
                let (changed, recovered_view) = {
                    let mut g = self.inner.write();
                    if g.local_screen != fresh {
                        g.local_screen = fresh.clone();
                        g.topology.update_host_screen(fresh);
                        let recovered = if g.viewer.is_some() {
                            self.recover_view(&mut g);
                            true
                        } else {
                            false
                        };
                        (true, recovered)
                    } else {
                        (false, false)
                    }
                };
                if changed {
                    self.sync_connected_edges();
                    if recovered_view {
                        *hot_remote = None;
                    }
                    self.broadcast_topology_sync();
                    rt.spawn({
                        let eng = self.clone();
                        async move {
                            eng.emit_snapshot().await;
                        }
                    });
                }
            }
            CapturedEvent::ElevatedForegroundBlocked => {
                let active_local = {
                    let g = self.inner.read();
                    !g.paused
                        && matches!(g.active_target, ActiveTarget::Local)
                        && !g.peers.is_empty()
                };
                if active_local {
                    self.push_log(
                        "focus.uipi_blocked",
                        "warn",
                        "Windows 安全机制（UIPI）拦截：当前前台窗口以管理员权限运行，普通权限无法跨屏。请切换至普通窗口或以管理员身份运行 CrossLink。",
                    );
                    self.emit_alert_overlay(OverlayEffectEvent::HandoffToast {
                        from_device: "管理员窗口保护".to_string(),
                        kind: "Windows UIPI 拦截".to_string(),
                        preview: "前台应用为管理员权限，请点击「以管理员身份重启」以全程跨屏"
                            .to_string(),
                    });
                }
            }
            CapturedEvent::HotkeyTriggered(hk) => {
                tracing::info!(target: "crosslink_audit", event = "hotkey.trigger", action = ?hk);
                let eng = self.clone();
                match hk {
                    GlobalHotkey::OpenClipboardVault => {
                        eng.emit_ui_action(UiActionEvent::ToggleClipboardVault);
                    }
                    GlobalHotkey::HandoffBeam => {
                        rt.spawn(async move {
                            if let Err(error) = eng.trigger_handoff(None).await {
                                tracing::warn!(target: "crosslink_audit", event = "handoff.failed", error = %error);
                            }
                        });
                    }
                    GlobalHotkey::FindCursorSonar => {
                        rt.spawn(async move {
                            eng.trigger_cursor_sonar().await;
                        });
                    }
                    GlobalHotkey::SyncLockAll => {
                        rt.spawn(async move {
                            if let Err(error) = eng.sync_lock_all().await {
                                tracing::warn!(target: "crosslink_audit", event = "lock.failed", error = %error);
                            }
                        });
                    }
                    GlobalHotkey::TriggerSnip => {
                        rt.spawn(async move {
                            eng.trigger_snip().await;
                        });
                    }
                }
            }
            CapturedEvent::EmergencyRelease => {
                *hot_remote = None;
                self.carrying_pin_active.store(false, Ordering::Release);
                self.remote_left_down.store(false, Ordering::Release);
                self.bump_hot_version();
                self.emit_overlay(OverlayEffectEvent::DragBadge {
                    visible: false,
                    summary: String::new(),
                    progress_pct: 0,
                    target_label: None,
                    target_kind: None,
                });
                let (prev_tx, cancelled_drag_id) = {
                    let mut g = self.inner.write();
                    let tx = match &g.active_target {
                        ActiveTarget::Remote { device_id, .. } => {
                            g.peers.get(device_id).map(|p| p.control_tx.clone())
                        }
                        ActiveTarget::Local => None,
                    };
                    let drag_id = g.outgoing_file_drag.take().map(|d| d.transfer_id);
                    g.carrying_pin = None;
                    g.close_view();
                    *edge_dwell = None;
                    g.active_target = ActiveTarget::Local;
                    Self::sync_udp_focus_locked(&g);
                    (tx, drag_id)
                };
                let screen = self.inner.read().local_screen.clone();
                capture.exit_remote_mode(
                    screen.virtual_x + screen.virtual_width / 2,
                    screen.virtual_y + screen.virtual_height / 2,
                );
                if let Some(tx) = prev_tx {
                    if let Some(transfer_id) = cancelled_drag_id {
                        if tx.try_send(ControlMessage::FileDragCancel { transfer_id }).is_err() {
                            tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                        }
                    }
                    if tx.try_send(ControlMessage::Input(InputEvent::ReleaseAll)).is_err() {
                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                    }
                    if tx.try_send(ControlMessage::Leave).is_err() {
                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                    }
                }
                self.push_log("focus.emergency_release", "warn", "触发紧急解锁快捷键 (Ctrl+Alt+Esc)，焦点已返回本机");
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
                if self.paused_atomic.load(Ordering::Relaxed)
                    || self.inner.read().incoming_file_drag.is_some()
                {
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
                        if g.headless(&target_id) {
                            g.cancel_pending(None);
                            capture.set_remote_file_dragging(false);
                            return;
                        }
                        if let Some(peer) = g.peers.get(&target_id) {
                            if peer.inject_ready != Some(true) {
                                let name = peer.identity.device_name.clone();
                                drop(g);
                                capture.set_remote_file_dragging(false);
                                self.emit_overlay(OverlayEffectEvent::DragDropResult {
                                    success: false,
                                    norm_x: None,
                                    norm_y: None,
                                    title: format!("无法拖入 {name}"),
                                    subtitle: "目标设备尚未授予辅助功能权限，请先在对方点击「一键修复签名并授权」".to_string(),
                                    destination_path: None,
                                    target_kind: DropTargetKind::ReceiveDir,
                                });
                                self.push_log("drag.permission_denied",
                                    "warn",
                                    format!("已阻止跨屏拖入 {name}：对方尚未授予系统辅助功能权限"),
                                );
                                return;
                            }
                            let peer_screen = peer.screen.clone();
                            let peer_name = peer.identity.device_name.clone();
                            let peer_os = peer.identity.os;
                            let ctrl_tx = peer.control_tx.clone();
                            let bulk_tx = peer.bulk_tx.clone();
                            let udp_peer = peer.udp_peer.clone();
                            let udp_abs = peer.udp_mouse_abs_capable;
                            let (cx, cy) =
                                edge_entry_coords(&peer_screen, edge.opposite(), normalized_pos);
                            let key_mode = g.config.cross_os_key_mode;
                            let profile = g.config.profile_for(&target_id, peer_os);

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
                                target_kind: None,
                                target_label: None,
                            });
                            Self::sync_udp_focus_locked(&g);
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
                                udp_abs,
                                host_screen,
                                key_mode,
                                profile,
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
                    udp_abs,
                    host_screen,
                    key_mode,
                    profile,
                )) = setup
                else {
                    capture.set_remote_file_dragging(false);
                    return;
                };

                let Some(bulk_tx) = bulk_tx else {
                    {
                        let mut g = self.inner.write();
                        g.outgoing_file_drag = None;
                        g.active_target = ActiveTarget::Local;
                        Self::sync_udp_focus_locked(&g);
                    }
                    capture.set_remote_file_dragging(false);
                    self.push_log("drag.bulk_unavailable",
                        "warn",
                        format!("跨屏拖拽失败：{peer_name} 的文件传输通道尚未就绪"),
                    );
                    return;
                };

                let ver = self.hot_state_version.fetch_add(1, Ordering::AcqRel) + 1;
                *hot_remote = Some(HotRemoteState {
                    version: ver,
                    device_id: target_id,
                    device_name: peer_name.clone(),
                    os: peer_os,
                    screen: peer_screen,
                    cursor_x: cx,
                    cursor_y: cy,
                    rem_x: 0.0,
                    rem_y: 0.0,
                    profile,
                    control_tx: ctrl_tx.clone(),
                    udp_peer,
                    udp_mouse_abs_capable: udp_abs,
                    headless_native_layout: None,
                    last_abs_sent_udp: None,
                    key_mode,
                });
                *edge_dwell = None;
                *edge_push_px = 0;
                *last_switch_time = Instant::now();
                self.last_switch_ms.store(now_epoch_ms(), Ordering::Relaxed);

                let anchor_x = host_screen.virtual_x + host_screen.virtual_width / 2;
                let anchor_y = host_screen.virtual_y + host_screen.virtual_height / 2;
                capture.enter_remote_mode(anchor_x, anchor_y);
                self.emit_overlay(OverlayEffectEvent::EdgePortal {
                    edge,
                    normalized_pos,
                    target_name: peer_name.clone(),
                    incoming: false,
                });
                self.emit_overlay(OverlayEffectEvent::DragBadge {
                    visible: true,
                    summary: format!("向 {peer_name} 拖入 {file_count} 个文件 · {summary}"),
                    progress_pct: 5,
                    target_label: None,
                    target_kind: None,
                });

                if ctrl_tx.try_send(ControlMessage::FileDragStart {
                    transfer_id: transfer_id.clone(),
                    files: offers,
                    total_bytes,
                    edge: edge.opposite(),
                    normalized_pos,
                }).is_err() {
                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                }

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

                let tid_send = transfer_id.clone();
                rt.spawn(async move {
                    if let Err(error) = bulk_tx
                        .send(BulkSendJob::Files {
                            transfer_id: tid_send,
                            entries,
                            drop_behavior: FileDropBehavior::CrossScreenDrop,
                        })
                        .await {
                        tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                    }
                });

                self.push_log("drag.started",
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
                    let g = self.inner.read();
                    g.outgoing_file_drag.as_ref().map(|d| {
                        let tx = g
                            .peers
                            .get(&d.target_device_id)
                            .map(|p| p.control_tx.clone());
                        let pct = if d.total_bytes > 0 {
                            ((d.transferred_bytes * 100) / d.total_bytes).min(100) as u8
                        } else {
                            100
                        };
                        (
                            d.transfer_id.clone(),
                            d.target_device_name.clone(),
                            d.summary.clone(),
                            d.target_label.clone(),
                            d.target_kind,
                            pct,
                            tx,
                        )
                    })
                };
                if let Some((transfer_id, peer_name, summary, target_label, target_kind, pct, Some(tx))) =
                    drop_info
                {
                    self.emit_overlay(OverlayEffectEvent::DragBadge {
                        visible: true,
                        summary: format!("正在落盘至 {peer_name} · {summary}"),
                        progress_pct: pct.max(92),
                        target_label,
                        target_kind,
                    });
                    if tx.try_send(ControlMessage::FileDragDrop {
                        transfer_id: transfer_id.clone(),
                    }).is_err() {
                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                    }
                    self.push_log("drag.released",
                        "info",
                        format!("已释放鼠标，正在等待 {peer_name} 写入目标位置..."),
                    );
                    // Safety auto-cleanup in case a legacy peer (< v0.2.4) never sends FileDragResult
                    let eng_fallback = self.clone();
                    let tid_fallback = transfer_id.clone();
                    rt.spawn(async move {
                        eng_fallback.emit_snapshot().await;
                        tokio::time::sleep(Duration::from_secs(12)).await;
                        let still_pending = {
                            let mut g = eng_fallback.inner.write();
                            if g.outgoing_file_drag
                                .as_ref()
                                .map(|d| d.transfer_id == tid_fallback)
                                .unwrap_or(false)
                            {
                                g.outgoing_file_drag = None;
                                true
                            } else {
                                false
                            }
                        };
                        if still_pending {
                            eng_fallback.emit_overlay(OverlayEffectEvent::DragBadge {
                                visible: false,
                                summary: String::new(),
                                progress_pct: 100,
                                target_label: None,
                                target_kind: None,
                            });
                            eng_fallback.emit_snapshot().await;
                        }
                    });
                } else {
                    self.emit_overlay(OverlayEffectEvent::DragBadge {
                        visible: false,
                        summary: String::new(),
                        progress_pct: 100,
                        target_label: None,
                        target_kind: None,
                    });
                }
            }
            CapturedEvent::LocalMouseMove { x, y } => {
                let prev_pos = *last_local_pos;
                *last_local_pos = (x, y);
                let (host_screen, delay_ms, dead_zone, fs_guard, barrier_px, mod_gate) = {
                    let g = self.inner.read();
                    if g.paused || !matches!(g.active_target, ActiveTarget::Local) {
                        *edge_dwell = None;
                        *edge_push_px = 0;
                        return;
                    }
                    (
                        g.local_screen.clone(),
                        g.config.edge_switch_delay_ms,
                        g.config.corner_dead_zone_px,
                        g.config.fullscreen_guard_enabled,
                        g.config.edge_barrier_threshold_px,
                        g.config.edge_modifier_gate,
                    )
                };

                let hit = detect_edge_hit(&host_screen, x, y, dead_zone);
                let edge_now = hit.map(|(edge, _)| edge);
                let (pending, blocked) = {
                    let g = self.inner.read();
                    (g.viewer.is_some(), g.blocked_edge)
                };
                if pending || blocked.is_some() {
                    let mut g = self.inner.write();
                    g.cancel_pending(edge_now);
                    if g.blocked_edge.is_some() && g.blocked_edge == edge_now {
                        *edge_dwell = None;
                        return;
                    }
                    g.blocked_edge = None;
                }
                if self.paused_atomic.load(Ordering::Relaxed)
                    || last_switch_time.elapsed() < Duration::from_millis(120)
                    || now_epoch_ms().saturating_sub(self.last_switch_ms.load(Ordering::Relaxed))
                        < 220
                {
                    *edge_dwell = None;
                    return;
                }
                let Some((edge, norm_pos)) = hit else {
                    *edge_dwell = None;
                    *edge_push_px = 0;
                    return;
                };

                // 1. Modifier Gate (e.g., require holding Ctrl / Alt / Shift to cross screen edges)
                if mod_gate != EdgeModifierGate::None {
                    let mods = capture.active_modifiers();
                    let passed = match mod_gate {
                        EdgeModifierGate::None => true,
                        EdgeModifierGate::Ctrl => mods.ctrl,
                        EdgeModifierGate::Alt => mods.alt,
                        EdgeModifierGate::Shift => mods.shift,
                    };
                    if !passed {
                        self.inner.write().cancel_pending(None);
                        *edge_dwell = None;
                        *edge_push_px = 0;
                        return;
                    }
                }

                // 2. Fullscreen Game / Video Auto-Guard (cached 250ms to stay zero-overhead)
                if fs_guard {
                    if last_fs_check.0.elapsed() >= Duration::from_millis(250) {
                        last_fs_check.1 = is_foreground_fullscreen();
                        last_fs_check.0 = Instant::now();
                    }
                    if last_fs_check.1 {
                        self.inner.write().cancel_pending(None);
                        *edge_dwell = None;
                        *edge_push_px = 0;
                        let now = now_epoch_ms();
                        let prev = self.last_fs_guard_log_ms.load(Ordering::Relaxed);
                        if now.saturating_sub(prev) >= 8_000 {
                            self.last_fs_guard_log_ms.store(now, Ordering::Relaxed);
                            self.push_log("focus.fullscreen_blocked",
                                "warn",
                                "全屏防误触已拦截本机边缘穿越（如需在全屏窗口下切屏，可在「精工调校」关闭全屏防误触）",
                            );
                        }
                        return;
                    }
                }

                // 3. Edge Barrier Resistance (require firm push distance against the border)
                if barrier_px > 0 {
                    let step = (x - prev_pos.0).abs().max((y - prev_pos.1).abs()).max(1);
                    *edge_push_px = edge_push_px.saturating_add(step);
                    if *edge_push_px < barrier_px {
                        return;
                    }
                }

                // 4. Dwell timer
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
                let mut blocked_peer_name: Option<String> = None;
                let target = {
                    let mut g = self.inner.write();
                    let Some(neighbor) = g.topology.neighbor_of(HOST_NODE_ID, edge) else {
                        g.cancel_pending(None);
                        *edge_dwell = None;
                        return;
                    };
                    let target_id = neighbor.device_id.clone();
                    if g.paused || !matches!(g.active_target, ActiveTarget::Local) { return; }
                    if g.headless(&target_id)
                        && (capture.left_button_down() || self.carrying_pin_active.load(Ordering::Acquire))
                    {
                        g.cancel_pending(None);
                        *edge_dwell = None;
                        return;
                    }
                    if !self.prepare_view_at(&mut g, &target_id, edge, Some((x, y))) {
                        if g.viewer.is_none() {
                            g.blocked_edge = Some(edge);
                            let (kind, preview, status, host_mons, peer_mons, screen_ok) =
                                Self::diagnose_headless_block(&g, &target_id);
                            drop(g);
                            *edge_dwell = None;
                            *edge_push_px = 0;
                            if last_switch_time.elapsed() >= Duration::from_secs(3) {
                                *last_switch_time = Instant::now();
                                tracing::warn!(
                                    target: "crosslink_audit",
                                    event = "desktop.prepare_blocked",
                                    peer = audit::id(&target_id),
                                    status = ?status,
                                    host_monitors = host_mons,
                                    peer_monitors = peer_mons,
                                    valid_screen = screen_ok,
                                    reason = kind
                                );
                                self.push_log(
                                    "desktop.blocked",
                                    "warn",
                                    format!("无屏模式暂未就绪（{kind}）：{preview}"),
                                );
                                self.emit_alert_overlay(OverlayEffectEvent::HandoffToast {
                                    from_device: "无屏模式".into(),
                                    kind: kind.into(),
                                    preview: preview.into(),
                                });
                            }
                        }
                        return;
                    }
                    let Some(peer) = g.peers.get(&target_id) else { return };
                    if peer.inject_ready != Some(true) {
                        blocked_peer_name = Some(peer.identity.device_name.clone());
                        None
                    } else {
                        let peer_screen = peer.screen.clone();
                        let peer_name = peer.identity.device_name.clone();
                        let peer_os = peer.identity.os;
                        let tx = peer.control_tx.clone();
                        let udp_peer = peer.udp_peer.clone();
                        let udp_abs = peer.udp_mouse_abs_capable;
                        let key_mode = g.config.cross_os_key_mode;
                        let profile = g.config.profile_for(&target_id, peer_os);
                        let (cx, cy) = edge_entry_coords(&peer_screen, edge.opposite(), norm_pos);
                        let paired_monitors = g.viewer.as_ref().map(|v| v.paired_monitors());

                        g.active_target = ActiveTarget::Remote {
                            device_id: target_id.clone(),
                            device_name: peer_name.clone(),
                            os: peer_os,
                            screen: peer_screen.clone(),
                            cursor_x: cx,
                            cursor_y: cy,
                        };
                        Self::sync_udp_focus_locked(&g);
                        Some((
                            target_id,
                            peer_name,
                            peer_os,
                            peer_screen,
                            cx,
                            cy,
                            tx,
                            udp_peer,
                            udp_abs,
                            key_mode,
                            profile,
                            paired_monitors,
                        ))
                    }
                };

                if let Some(name) = blocked_peer_name {
                    *edge_dwell = None;
                    *edge_push_px = 0;
                    if last_switch_time.elapsed() >= Duration::from_secs(3) {
                        *last_switch_time = Instant::now();
                    self.last_switch_ms.store(now_epoch_ms(), Ordering::Relaxed);
                        self.emit_overlay(OverlayEffectEvent::HandoffToast {
                            from_device: name.clone(),
                            kind: "未授权保护".to_string(),
                            preview: format!(
                                "请在 {name} 点击「一键修复签名并授权」开启辅助功能后再移入"
                            ),
                        });
                        self.push_log("focus.permission_denied",
                            "warn",
                            format!("已阻止鼠标切入未授权设备 {name}（防主控鼠标失控）"),
                        );
                    }
                    return;
                }
                let Some(target) = target else {
                    return;
                };

                tracing::info!(target: "crosslink_audit", event = "focus.switch", peer = audit::id(&target.0), edge = ?edge, mode = ?target.9);
                let is_headless_active = self.desktop_viewer_active.load(Ordering::Acquire);
                let native_layout_opt = is_headless_active.then(|| {
                    compute_headless_native_layout(
                        &host_screen,
                        &target.3,
                        target.11.as_deref(),
                    )
                });
                let ver = self.hot_state_version.fetch_add(1, Ordering::AcqRel) + 1;
                *hot_remote = Some(HotRemoteState {
                    version: ver,
                    device_id: target.0,
                    device_name: target.1.clone(),
                    os: target.2,
                    screen: target.3,
                    cursor_x: target.4,
                    cursor_y: target.5,
                    rem_x: 0.0,
                    rem_y: 0.0,
                    profile: target.10,
                    control_tx: target.6.clone(),
                    udp_peer: target.7,
                    udp_mouse_abs_capable: target.8,
                    headless_native_layout: None,
                    last_abs_sent_udp: None,
                    key_mode: target.9,
                });

                *edge_dwell = None;
                *edge_push_px = 0;
                *last_switch_time = Instant::now();
                self.last_switch_ms.store(now_epoch_ms(), Ordering::Relaxed);

                let anchor_x = host_screen.virtual_x + host_screen.virtual_width / 2;
                let anchor_y = host_screen.virtual_y + host_screen.virtual_height / 2;
                let mut activated_native_layout: Option<HeadlessNativeLayout> = None;
                let mut native_entry_mapped: Option<((f32, f32), (i32, i32))> = None;
                {
                    let mut g = self.inner.write();
                    if !matches!(&g.active_target, ActiveTarget::Remote { device_id, .. }
                        if g.peers.get(device_id).is_some_and(|p| p.control_tx.same_channel(&target.6))) {
                        *hot_remote = None;
                        return;
                    }
                    if target.6.try_send(ControlMessage::Enter {
                        edge: edge.opposite(),
                        normalized_pos: norm_pos,
                    }).is_err() {
                        g.close_view();
                        g.active_target = ActiveTarget::Local;
                        Self::sync_udp_focus_locked(&g);
                        *hot_remote = None;
                        return;
                    }
                    if let Some(layout) = native_layout_opt {
                        let (ex, ey) =
                            headless_native_entry_coords(&layout, edge.opposite(), norm_pos);
                        if capture.enter_headless_native_cursor_ex(
                            ex,
                            ey,
                            layout.outer_bounds,
                            layout.apply_clip,
                        ) {
                            native_entry_mapped = Some(map_headless_native_cursor(&layout, ex, ey));
                            activated_native_layout = Some(layout);
                        } else {
                            capture.enter_remote_mode(anchor_x, anchor_y);
                        }
                    } else {
                        capture.enter_remote_mode(anchor_x, anchor_y);
                    }
                }
                if let (Some(layout), Some(((nx, ny), (rx, ry)))) =
                    (activated_native_layout, native_entry_mapped)
                {
                    self.desktop_native_cursor.store(true, Ordering::Release);
                    self.update_desktop_cursor(nx, ny);
                    self.desktop_cursor_notify.notify_waiters();
                    if let Some(hr) = hot_remote.as_mut() {
                        hr.headless_native_layout = Some(layout);
                        hr.cursor_x = rx;
                        hr.cursor_y = ry;
                        let _ = hr.control_tx.try_send(ControlMessage::Input(
                            InputEvent::MouseMoveAbs {
                                norm_x: nx,
                                norm_y: ny,
                            },
                        ));
                    }
                } else {
                    self.desktop_native_cursor.store(false, Ordering::Release);
                    if let Some(hr) = hot_remote.as_ref() {
                        let (norm_x, norm_y) =
                            screen_norm_coords(&hr.screen, hr.cursor_x, hr.cursor_y);
                        self.update_desktop_cursor(norm_x, norm_y);
                    }
                }
                self.emit_overlay(OverlayEffectEvent::EdgePortal {
                    edge,
                    normalized_pos: norm_pos,
                    target_name: target.1.clone(),
                    incoming: false,
                });
                debug!("Switched cursor focus to remote peer {}", target.1);
                self.broadcast_topology_sync();

                rt.spawn({
                    let eng = self.clone();
                    async move {
                        eng.emit_snapshot().await;
                    }
                });
            }
            CapturedEvent::HeadlessNativeMove {
                x,
                y,
                push_x,
                push_y,
            } => {
                if self.paused_atomic.load(Ordering::Relaxed)
                    || !self.desktop_native_cursor.load(Ordering::Acquire)
                {
                    return;
                }
                let want_exit = push_x.abs() >= HEADLESS_NATIVE_EXIT_PUSH_PX
                    || push_y.abs() >= HEADLESS_NATIVE_EXIT_PUSH_PX;

                // Fast zero-lock path for interior hardware cursor motion.
                let cur_ver = self.hot_state_version.load(Ordering::Acquire);
                if !want_exit {
                    if let Some(hr) = hot_remote.as_mut() {
                        if hr.version == cur_ver {
                            if let Some(layout) = hr.headless_native_layout.as_ref() {
                                let ((norm_x, norm_y), (rx, ry)) =
                                    map_headless_native_cursor(layout, x, y);
                                hr.cursor_x = rx;
                                hr.cursor_y = ry;
                                send_headless_abs(hr, norm_x, norm_y);
                                return;
                            }
                        }
                    }
                }

                // Slow path: refresh state or evaluate boundary exit push.
                let mut switch_action: Option<(
                    mpsc::Sender<ControlMessage>,
                    Option<(mpsc::Sender<ControlMessage>, Edge, f32, (i32, i32))>,
                    Option<(i32, i32, Edge, f32, String)>,
                )> = None;
                let mut refreshed_hot: Option<HotRemoteState> = None;
                let mut send_norm: Option<(f32, f32)> = None;
                {
                    let mut g = self.inner.write();
                    if g.paused {
                        return;
                    }
                    let dead_zone = g.config.corner_dead_zone_px;
                    let key_mode = g.config.cross_os_key_mode;
                    let host_screen = g.local_screen.clone();
                    let ActiveTarget::Remote {
                        device_id,
                        device_name,
                        os,
                        screen,
                        ..
                    } = g.active_target.clone()
                    else {
                        *hot_remote = None;
                        return;
                    };
                    let paired_monitors = g.viewer.as_ref().map(|v| v.paired_monitors());
                    let layout = compute_headless_native_layout(
                        &host_screen,
                        &screen,
                        paired_monitors.as_deref(),
                    );
                    let ((norm_x, norm_y), (remote_x, remote_y)) =
                        map_headless_native_cursor(&layout, x, y);
                    let profile = g.config.profile_for(&device_id, os);
                    let Some((cur_tx, cur_udp, cur_udp_abs)) = g
                        .peers
                        .get(&device_id)
                        .map(|p| (p.control_tx.clone(), p.udp_peer.clone(), p.udp_mouse_abs_capable))
                    else {
                        *hot_remote = None;
                        return;
                    };

                    let crossed =
                        eval_headless_exit_edge(&layout, x, y, push_x, push_y, dead_zone);

                    if let Some((out_edge, norm_pos)) = crossed {
                        if let Some(neighbor) = g.topology.neighbor_of(&device_id, out_edge) {
                            let holding_drag = self.remote_left_down.load(Ordering::Acquire)
                                || self.carrying_pin_active.load(Ordering::Acquire);
                            let in_switch_cooldown = now_epoch_ms()
                                .saturating_sub(self.last_switch_ms.load(Ordering::Relaxed))
                                < 180;
                            if !holding_drag && !in_switch_cooldown {
                                let next_id = neighbor.device_id.clone();
                                if next_id == HOST_NODE_ID {
                                    let paired_host: Option<Vec<MonitorRect>> = paired_monitors
                                        .as_ref()
                                        .map(|ps| ps.iter().map(|(h, _)| h.clone()).collect());
                                    let (rx, ry) = headless_exit_reentry_coords(
                                        &host_screen,
                                        paired_host.as_deref(),
                                        out_edge,
                                        norm_pos,
                                    );
                                    let local_name = g.config.device_name.clone();
                                    g.close_view();
                                    g.active_target = ActiveTarget::Local;
                                    Self::sync_udp_focus_locked(&g);
                                    switch_action = Some((
                                        cur_tx.clone(),
                                        None,
                                        Some((rx, ry, out_edge.opposite(), norm_pos, local_name)),
                                    ));
                                } else if let Some(next_peer) = g
                                    .peers
                                    .get(&next_id)
                                    .filter(|p| p.inject_ready == Some(true) && !g.headless(&next_id))
                                {
                                    let next_screen = next_peer.screen.clone();
                                    let next_name = next_peer.identity.device_name.clone();
                                    let next_os = next_peer.identity.os;
                                    let next_tx = next_peer.control_tx.clone();
                                    let next_udp = next_peer.udp_peer.clone();
                                    let next_udp_abs = next_peer.udp_mouse_abs_capable;
                                    let next_profile = g.config.profile_for(&next_id, next_os);
                                    let (ecx, ecy) = edge_entry_coords(
                                        &next_screen,
                                        out_edge.opposite(),
                                        norm_pos,
                                    );
                                    let anchor = (
                                        host_screen.virtual_x + host_screen.virtual_width / 2,
                                        host_screen.virtual_y + host_screen.virtual_height / 2,
                                    );
                                    g.close_view();
                                    g.active_target = ActiveTarget::Remote {
                                        device_id: next_id.clone(),
                                        device_name: next_name.clone(),
                                        os: next_os,
                                        screen: next_screen.clone(),
                                        cursor_x: ecx,
                                        cursor_y: ecy,
                                    };
                                    Self::sync_udp_focus_locked(&g);
                                    refreshed_hot = Some(HotRemoteState {
                                        version: 0,
                                        device_id: next_id,
                                        device_name: next_name,
                                        os: next_os,
                                        screen: next_screen,
                                        cursor_x: ecx,
                                        cursor_y: ecy,
                                        rem_x: 0.0,
                                        rem_y: 0.0,
                                        profile: next_profile,
                                        control_tx: next_tx.clone(),
                                        udp_peer: next_udp,
                                        udp_mouse_abs_capable: next_udp_abs,
                                        headless_native_layout: None,
                                        last_abs_sent_udp: None,
                                        key_mode,
                                    });
                                    switch_action = Some((
                                        cur_tx.clone(),
                                        Some((next_tx, out_edge.opposite(), norm_pos, anchor)),
                                        None,
                                    ));
                                }
                            }
                        }
                    }

                    if switch_action.is_none() {
                        if let ActiveTarget::Remote {
                            cursor_x: cx,
                            cursor_y: cy,
                            ..
                        } = &mut g.active_target
                        {
                            *cx = remote_x;
                            *cy = remote_y;
                        }
                        refreshed_hot = Some(HotRemoteState {
                            version: self.hot_state_version.load(Ordering::Acquire),
                            device_id,
                            device_name,
                            os,
                            screen,
                            cursor_x: remote_x,
                            cursor_y: remote_y,
                            rem_x: 0.0,
                            rem_y: 0.0,
                            profile,
                            control_tx: cur_tx,
                            udp_peer: cur_udp,
                            udp_mouse_abs_capable: cur_udp_abs,
                            headless_native_layout: Some(layout),
                            last_abs_sent_udp: None,
                            key_mode,
                        });
                        send_norm = Some((norm_x, norm_y));
                    }
                }

                if let Some((leave_tx, enter_next, return_local)) = switch_action {
                    self.remote_left_down.store(false, Ordering::Release);
                    let ver = self.hot_state_version.fetch_add(1, Ordering::AcqRel) + 1;
                    if let Some(mut hr) = refreshed_hot {
                        hr.version = ver;
                        *hot_remote = Some(hr);
                    } else {
                        *hot_remote = None;
                    }
                    *last_switch_time = Instant::now();
                    self.last_switch_ms.store(now_epoch_ms(), Ordering::Relaxed);
                    if leave_tx.try_send(ControlMessage::Leave).is_err() {
                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                    }
                    if let Some((rx, ry, edge, norm_pos, local_name)) = return_local {
                        capture.exit_remote_mode(rx, ry);
                        self.emit_overlay(OverlayEffectEvent::EdgePortal {
                            edge,
                            normalized_pos: norm_pos,
                            target_name: local_name,
                            incoming: true,
                        });
                    }
                    if let Some((next_tx, edge, norm_pos, (ax, ay))) = enter_next {
                        capture.enter_remote_mode(ax, ay);
                        if next_tx
                            .try_send(ControlMessage::Enter {
                                edge,
                                normalized_pos: norm_pos,
                            })
                            .is_err()
                        {
                            tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                        }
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
                    if let (Some((nx, ny)), Some(hr)) = (send_norm, hot_remote.as_mut()) {
                        send_headless_abs(hr, nx, ny);
                    }
                }
            }
            CapturedEvent::RemoteInput(input_ev) => {
                if self.paused_atomic.load(Ordering::Relaxed) {
                    return;
                }

                // === ULTRA-LOW-LATENCY LOCK-FREE HOT PATH WITH PER-DEVICE ERGONOMICS ===
                let cur_ver = self.hot_state_version.load(Ordering::Acquire);
                if let Some(hr) = hot_remote.as_mut() {
                    if hr.version == cur_ver {
                        match input_ev {
                            InputEvent::MouseMoveRel { dx, dy } => {
                                let sens = hr.profile.sensitivity.clamp(0.25, 3.5);
                                let fx = dx as f32 * sens + hr.rem_x;
                                let fy = dy as f32 * sens + hr.rem_y;
                                let sdx = fx.trunc() as i32;
                                let sdy = fy.trunc() as i32;
                                hr.rem_x = fx - sdx as f32;
                                hr.rem_y = fy - sdy as f32;
                                if sdx == 0 && sdy == 0 {
                                    return;
                                }

                                let nx = hr.cursor_x + sdx;
                                let ny = hr.cursor_y + sdy;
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
                                    if self.desktop_viewer_active.load(Ordering::Relaxed) {
                                        let (norm_x, norm_y) =
                                            screen_norm_coords(&hr.screen, nx, ny);
                                        self.update_desktop_cursor(norm_x, norm_y);
                                        // Send normalized absolute coordinates over UDP Fast-Lane (with
                                        // monotonic seq drop) or coalesced TCP so cursor stays locked
                                        // with zero drift and zero TCP queueing lag.
                                        send_headless_abs(hr, norm_x, norm_y);
                                        return;
                                    }
                                    let sent_udp = hr
                                        .udp_peer
                                        .as_ref()
                                        .map(|u| u.send_mouse_rel(sdx, sdy))
                                        .unwrap_or(false);
                                    if !sent_udp {
                                        if hr.control_tx.try_send(ControlMessage::Input(
                                            InputEvent::MouseMoveRel { dx: sdx, dy: sdy },
                                        )).is_err() {
                                            tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                        }
                                    }
                                    return;
                                }
                            }
                            InputEvent::MouseWheel { dx, dy } => {
                                flush_udp_abs_before_tcp_action(hr);
                                let out_dx = if hr.profile.invert_scroll_x { -dx } else { dx };
                                let out_dy = if hr.profile.invert_scroll_y { -dy } else { dy };
                                if hr.control_tx.try_send(ControlMessage::Input(
                                    InputEvent::MouseWheel {
                                        dx: out_dx,
                                        dy: out_dy,
                                    },
                                )).is_err() {
                                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                }
                                return;
                            }
                            InputEvent::MouseButton {
                                button: btn @ (MouseButton::Back | MouseButton::Forward),
                                pressed,
                            } if hr.os == OsKind::MacOS && hr.profile.side_buttons_as_spaces => {
                                // Map Mouse Back/Forward side buttons to macOS Desktop Space switching!
                                if pressed {
                                    let arrow = if btn == MouseButton::Back {
                                        KeyCode::ArrowLeft
                                    } else {
                                        KeyCode::ArrowRight
                                    };
                                    if hr.control_tx.try_send(ControlMessage::Input(
                                        InputEvent::Key {
                                            code: KeyCode::ControlLeft,
                                            pressed: true,
                                        },
                                    )).is_err() {
                                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                    }
                                    if hr.control_tx.try_send(ControlMessage::Input(
                                        InputEvent::Key {
                                            code: arrow,
                                            pressed: true,
                                        },
                                    )).is_err() {
                                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                    }
                                    if hr.control_tx.try_send(ControlMessage::Input(
                                        InputEvent::Key {
                                            code: arrow,
                                            pressed: false,
                                        },
                                    )).is_err() {
                                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                    }
                                    if hr.control_tx.try_send(ControlMessage::Input(
                                        InputEvent::Key {
                                            code: KeyCode::ControlLeft,
                                            pressed: false,
                                        },
                                    )).is_err() {
                                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                    }
                                }
                                return;
                            }
                            InputEvent::Key { code, pressed } => {
                                let final_code = map_cross_os_key(
                                    code,
                                    OsKind::current(),
                                    hr.os,
                                    hr.key_mode,
                                );
                                if hr.control_tx.try_send(ControlMessage::Input(
                                    InputEvent::Key {
                                        code: final_code,
                                        pressed,
                                    },
                                )).is_err() {
                                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                }
                                return;
                            }
                            InputEvent::MouseButton {
                                button: MouseButton::Left,
                                pressed: false,
                            } if self.carrying_pin_active.swap(false, Ordering::AcqRel) => {
                                self.remote_left_down.store(false, Ordering::Release);
                                self.complete_host_pin_carry_drop();
                                return;
                            }
                            other => {
                                if matches!(other, InputEvent::MouseButton { .. }) {
                                    flush_udp_abs_before_tcp_action(hr);
                                }
                                if let InputEvent::MouseButton {
                                    button: MouseButton::Left,
                                    pressed,
                                } = other
                                {
                                    self.remote_left_down.store(pressed, Ordering::Release);
                                }
                                if hr.control_tx.try_send(ControlMessage::Input(other)).is_err() {
                                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                }
                                return;
                            }
                        }
                    }
                }

                // === SLOW PATH: Edge Crossing / State Refresh ===
                let mut switch_action: Option<(
                    Option<mpsc::Sender<ControlMessage>>,
                    Option<String>,
                    Option<(mpsc::Sender<ControlMessage>, Edge, f32)>,
                    Option<(i32, i32, Edge, f32, String)>,
                )> = None;
                let mut forward_packet: Option<(
                    mpsc::Sender<ControlMessage>,
                    Option<Arc<UdpPeerHandle>>,
                    bool,
                    InputEvent,
                )> = None;
                let mut refreshed_hot: Option<HotRemoteState> = None;

                {
                    let mut g = self.inner.write();
                    if g.paused {
                        return;
                    }
                    let dead_zone = g.config.corner_dead_zone_px;
                    let key_mode = g.config.cross_os_key_mode;
                    let host_screen = g.local_screen.clone();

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
                        device_name,
                        os,
                        screen,
                        cursor_x,
                        cursor_y,
                    } = g.active_target.clone()
                    else {
                        *hot_remote = None;
                        return;
                    };

                    let profile = g.config.profile_for(&device_id, os);

                    let Some((cur_tx, cur_udp, cur_udp_abs)) = g
                        .peers
                        .get(&device_id)
                        .map(|p| (p.control_tx.clone(), p.udp_peer.clone(), p.udp_mouse_abs_capable))
                    else {
                        *hot_remote = None;
                        return;
                    };
                    let native_layout = self
                        .desktop_native_cursor
                        .load(Ordering::Acquire)
                        .then(|| {
                            let paired = g.viewer.as_ref().map(|v| v.paired_monitors());
                            compute_headless_native_layout(&host_screen, &screen, paired.as_deref())
                        });

                    match input_ev {
                        InputEvent::MouseMoveRel { dx, dy } => {
                            let sens = profile.sensitivity.clamp(0.25, 3.5);
                            let sdx = (dx as f32 * sens).round() as i32;
                            let sdy = (dy as f32 * sens).round() as i32;
                            let nx = cursor_x + sdx;
                            let ny = cursor_y + sdy;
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
                                    let holding_drag = self.remote_left_down.load(Ordering::Acquire)
                                        || self.carrying_pin_active.load(Ordering::Acquire);
                                    let in_switch_cooldown = now_epoch_ms()
                                        .saturating_sub(self.last_switch_ms.load(Ordering::Relaxed))
                                        < 180;
                                    if holding_drag {
                                        // User is holding Left Mouse Button on Client while pushing
                                        // against a connected edge (dragging a floating Pin, carrying
                                        // a cross-screen Pin, dragging OS files, or snapping a window!).
                                        // Keep focus on Client, clamp cursor onto the boundary, and
                                        // probe Client for Pin/File handoff!
                                        let now = now_epoch_ms();
                                        let prev = self.last_edge_probe_ms.load(Ordering::Relaxed);
                                        if now.saturating_sub(prev) >= 90 {
                                            self.last_edge_probe_ms.store(now, Ordering::Relaxed);
                                            if cur_tx.try_send(ControlMessage::EdgeDragProbe {
                                                edge: out_edge,
                                                normalized_pos: norm_pos,
                                            }).is_err() {
                                                tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                            }
                                        }
                                    } else if !in_switch_cooldown {
                                        let next_id = neighbor.device_id.clone();
                                        let cancelled_drag =
                                            g.outgoing_file_drag.take().map(|d| d.transfer_id);
                                        if next_id == HOST_NODE_ID {
                                            let paired_host: Option<Vec<MonitorRect>> = g
                                                .viewer
                                                .as_ref()
                                                .map(|v| {
                                                    v.displays
                                                        .iter()
                                                        .map(|d| d.host_monitor.clone())
                                                        .collect()
                                                });
                                            let (rx, ry) = headless_exit_reentry_coords(
                                                &host_screen,
                                                paired_host.as_deref(),
                                                out_edge,
                                                norm_pos,
                                            );
                                            let local_name = g.config.device_name.clone();
                                            g.close_view();
                                            g.active_target = ActiveTarget::Local;
                                            Self::sync_udp_focus_locked(&g);
                                            switch_action = Some((
                                                Some(cur_tx.clone()),
                                                cancelled_drag,
                                                None,
                                                Some((rx, ry, out_edge.opposite(), norm_pos, local_name)),
                                            ));
                                        } else if let Some(next_peer) = g.peers.get(&next_id)
                                            .filter(|p| p.inject_ready == Some(true) && !g.headless(&next_id))
                                        {
                                            let next_screen = next_peer.screen.clone();
                                            let next_name = next_peer.identity.device_name.clone();
                                            let next_os = next_peer.identity.os;
                                            let next_tx = next_peer.control_tx.clone();
                                            let next_udp = next_peer.udp_peer.clone();
                                            let next_udp_abs = next_peer.udp_mouse_abs_capable;
                                            let next_profile = g.config.profile_for(&next_id, next_os);
                                            let (ecx, ecy) = edge_entry_coords(
                                                &next_screen,
                                                out_edge.opposite(),
                                                norm_pos,
                                            );
                                            g.close_view();
                                            g.active_target = ActiveTarget::Remote {
                                                device_id: next_id.clone(),
                                                device_name: next_name.clone(),
                                                os: next_os,
                                                screen: next_screen.clone(),
                                                cursor_x: ecx,
                                                cursor_y: ecy,
                                            };
                                            Self::sync_udp_focus_locked(&g);
                                            refreshed_hot = Some(HotRemoteState {
                                                version: 0,
                                                device_id: next_id,
                                                device_name: next_name,
                                                os: next_os,
                                                screen: next_screen,
                                                cursor_x: ecx,
                                                cursor_y: ecy,
                                                rem_x: 0.0,
                                                rem_y: 0.0,
                                                profile: next_profile,
                                                control_tx: next_tx.clone(),
                                                udp_peer: next_udp,
                                                udp_mouse_abs_capable: next_udp_abs,
                                                headless_native_layout: None,
                                                last_abs_sent_udp: None,
                                                key_mode,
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
                                let headless_active =
                                    self.desktop_viewer_active.load(Ordering::Relaxed);
                                let (norm_x, norm_y) =
                                    screen_norm_coords(&screen, clamped_x, clamped_y);
                                if headless_active {
                                    self.update_desktop_cursor(norm_x, norm_y);
                                }
                                refreshed_hot = Some(HotRemoteState {
                                    version: self.hot_state_version.load(Ordering::Acquire),
                                    device_id,
                                    device_name,
                                    os,
                                    screen,
                                    cursor_x: clamped_x,
                                    cursor_y: clamped_y,
                                    rem_x: 0.0,
                                    rem_y: 0.0,
                                    profile,
                                    control_tx: cur_tx.clone(),
                                    udp_peer: cur_udp.clone(),
                                    udp_mouse_abs_capable: cur_udp_abs,
                                    headless_native_layout: native_layout,
                                    last_abs_sent_udp: None,
                                    key_mode,
                                });
                                forward_packet = Some(if headless_active {
                                    (
                                        cur_tx,
                                        cur_udp,
                                        cur_udp_abs,
                                        InputEvent::MouseMoveAbs { norm_x, norm_y },
                                    )
                                } else {
                                    (
                                        cur_tx,
                                        cur_udp,
                                        false,
                                        InputEvent::MouseMoveRel { dx: sdx, dy: sdy },
                                    )
                                });
                            }
                        }
                        InputEvent::MouseWheel { dx, dy } => {
                            let out_dx = if profile.invert_scroll_x { -dx } else { dx };
                            let out_dy = if profile.invert_scroll_y { -dy } else { dy };
                            refreshed_hot = Some(HotRemoteState {
                                version: self.hot_state_version.load(Ordering::Acquire),
                                device_id,
                                device_name,
                                os,
                                screen,
                                cursor_x,
                                cursor_y,
                                rem_x: 0.0,
                                rem_y: 0.0,
                                profile,
                                control_tx: cur_tx.clone(),
                                udp_peer: cur_udp,
                                udp_mouse_abs_capable: cur_udp_abs,
                                headless_native_layout: native_layout,
                                last_abs_sent_udp: None,
                                key_mode,
                            });
                            forward_packet = Some((
                                cur_tx,
                                None,
                                false,
                                InputEvent::MouseWheel {
                                    dx: out_dx,
                                    dy: out_dy,
                                },
                            ));
                        }
                        InputEvent::Key { code, pressed } => {
                            let final_code =
                                map_cross_os_key(code, OsKind::current(), os, key_mode);
                            refreshed_hot = Some(HotRemoteState {
                                version: self.hot_state_version.load(Ordering::Acquire),
                                device_id,
                                device_name,
                                os,
                                screen,
                                cursor_x,
                                cursor_y,
                                rem_x: 0.0,
                                rem_y: 0.0,
                                profile,
                                control_tx: cur_tx.clone(),
                                udp_peer: cur_udp,
                                udp_mouse_abs_capable: cur_udp_abs,
                                headless_native_layout: native_layout,
                                last_abs_sent_udp: None,
                                key_mode,
                            });
                            forward_packet = Some((
                                cur_tx,
                                None,
                                false,
                                InputEvent::Key {
                                    code: final_code,
                                    pressed,
                                },
                            ));
                        }
                        InputEvent::MouseButton {
                            button: MouseButton::Left,
                            pressed: false,
                        } if self.carrying_pin_active.swap(false, Ordering::AcqRel) => {
                            self.remote_left_down.store(false, Ordering::Release);
                            if let Some((pid, pin_id)) = g.carrying_pin.take() {
                                if let Some(peer) = g.peers.get(&pid) {
                                    if peer
                                        .control_tx
                                        .try_send(ControlMessage::PinCarryDrop { pin_id }).is_err() {
                                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                    }
                                }
                            }
                            return;
                        }
                        other => {
                            if let InputEvent::MouseButton {
                                button: MouseButton::Left,
                                pressed,
                            } = other
                            {
                                self.remote_left_down.store(pressed, Ordering::Release);
                            }
                            refreshed_hot = Some(HotRemoteState {
                                version: self.hot_state_version.load(Ordering::Acquire),
                                device_id,
                                device_name,
                                os,
                                screen,
                                cursor_x,
                                cursor_y,
                                rem_x: 0.0,
                                rem_y: 0.0,
                                profile,
                                control_tx: cur_tx.clone(),
                                udp_peer: cur_udp,
                                udp_mouse_abs_capable: cur_udp_abs,
                                headless_native_layout: native_layout,
                                last_abs_sent_udp: None,
                                key_mode,
                            });
                            forward_packet = Some((cur_tx, None, false, other));
                        }
                    }
                }

                if let Some((leave_tx, cancelled_drag, enter_next, return_local)) = switch_action {
                    self.remote_left_down.store(false, Ordering::Release);
                    let ver = self.hot_state_version.fetch_add(1, Ordering::AcqRel) + 1;
                    if let Some(mut hr) = refreshed_hot {
                        hr.version = ver;
                        *hot_remote = Some(hr);
                    } else {
                        *hot_remote = None;
                    }
                    *last_switch_time = Instant::now();
                    self.last_switch_ms.store(now_epoch_ms(), Ordering::Relaxed);
                    if let Some(tx) = leave_tx {
                        if let Some(transfer_id) = cancelled_drag {
                            capture.set_remote_file_dragging(false);
                            self.emit_overlay(OverlayEffectEvent::DragBadge {
                                visible: false,
                                summary: String::new(),
                                progress_pct: 0,
                                target_label: None,
                                target_kind: None,
                            });
                            if tx.try_send(ControlMessage::FileDragCancel { transfer_id }).is_err() {
                                tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                            }
                        }
                        if tx.try_send(ControlMessage::Leave).is_err() {
                            tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                        }
                    }
                    if let Some((rx, ry, edge, norm_pos, local_name)) = return_local {
                        capture.exit_remote_mode(rx, ry);
                        self.emit_overlay(OverlayEffectEvent::EdgePortal {
                            edge,
                            normalized_pos: norm_pos,
                            target_name: local_name,
                            incoming: true,
                        });
                    }
                    if let Some((next_tx, edge, norm_pos)) = enter_next {
                        if next_tx.try_send(ControlMessage::Enter {
                            edge,
                            normalized_pos: norm_pos,
                        }).is_err() {
                            tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                        }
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
                    if let Some((tx, udp_opt, udp_abs, ev)) = forward_packet {
                        match ev {
                            InputEvent::MouseMoveRel { dx, dy } => {
                                let sent_udp = udp_opt
                                    .as_ref()
                                    .map(|u| u.send_mouse_rel(dx, dy))
                                    .unwrap_or(false);
                                if !sent_udp {
                                    if tx.try_send(ControlMessage::Input(ev)).is_err() {
                                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                    }
                                }
                            }
                            InputEvent::MouseMoveAbs { norm_x, norm_y } => {
                                let sent_udp = udp_abs
                                    && udp_opt
                                        .as_ref()
                                        .map(|u| u.send_mouse_abs(norm_x, norm_y))
                                        .unwrap_or(false);
                                if !sent_udp {
                                    if tx.try_send(ControlMessage::Input(ev)).is_err() {
                                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                    }
                                } else if let Some(hr) = hot_remote.as_mut() {
                                    hr.last_abs_sent_udp = Some((norm_x, norm_y));
                                }
                            }
                            other => {
                                if tx.try_send(ControlMessage::Input(other)).is_err() {
                                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Start Client (被控端) mode: connect to a remote Host and inject received input events.
    async fn run_client(
        self: &Arc<Self>,
        host_addr: String,
        pin: String,
        paused: bool,
    ) -> Result<(), String> {
        let injector =
            create_injector().map_err(|e| format!("无法初始化本机输入注入器: {e}"))?;
        let injector_arc: Arc<Box<dyn InputInjector>> = Arc::new(injector);
        *self.client_injector.write() = Some(injector_arc.clone());

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let local_screen = get_screen_info();

        self.paused_atomic.store(paused, Ordering::Release);
        {
            let mut g = self.inner.write();
            g.role = DeviceRole::Client;
            g.paused = paused;
            g.local_screen = local_screen;
            g.client_udp_active = false;
            g.incoming_file_drag = None;
            g.client_status_message = format!("正在连接 {host_addr} ...");
            g.session_shutdown = Some(shutdown_tx);
            g.config.last_host_addr = host_addr.clone();
            g.config.pin = pin.clone();
            self.save_session(&mut g.config, DeviceRole::Client, paused)?;
        }
        self.refresh_beacon();
        self.push_log("client.started", "info", format!("启动被控模式，目标主控端: {host_addr}"));
        if !check_platform_diagnostics().inject_ready {
            self.push_log("permissions.missing",
                "warn",
                "缺少系统辅助功能/输入注入权限：软件更新后请在系统设置「隐私与安全性 -> 辅助功能」中移除并重新勾选 CrossLink KVM！",
            );
        }
        self.emit_snapshot().await;

        let eng = self.clone();
        let client_task = tokio::spawn(async move {
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }

                let started = Instant::now();
                tracing::debug!(target: "crosslink_audit", event = "handshake.connect");
                let fresh_screen = get_screen_info();
                {
                    let mut g = eng.inner.write();
                    g.local_screen = fresh_screen;
                }
                let (client_id, client_screen, _) = eng.local_identity();
                let connected = tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => break,
                    result = connect_handshake(
                        &host_addr,
                        ChannelKind::ControlInput,
                        client_id.clone(),
                        client_screen.clone(),
                        &pin,
                    ) => result,
                };
                match connected {
                    Ok(conn) => {
                        let host_name = conn.peer_identity.device_name.clone();
                        let host_id = conn.peer_identity.device_id.clone();
                        tracing::info!(target: "crosslink_audit", event = "handshake.connected",
                            peer = audit::id(&host_id), elapsed_ms = started.elapsed().as_millis() as u64);
                        let host_udp_addr = conn.peer_addr;
                        let udp_keys = conn.udp_keys;

                        let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlMessage>(512);
                        let (bulk_tx, mut bulk_rx) = mpsc::channel::<BulkSendJob>(32);
                        let (conn_stop_tx, conn_stop_rx) = watch::channel(false);
                        let (status_tx, mut status_rx) = watch::channel(DesktopStatus::Unsupported);

                        eng.client_host_uipi_capable
                            .store(conn.uipi_notice_capable, Ordering::Release);
                        eng.client_uipi_was_blocked.store(false, Ordering::Release);
                        eng.client_uipi_last_check_ms.store(0, Ordering::Relaxed);
                        eng.client_uipi_last_notice_ms.store(0, Ordering::Relaxed);

                        // Launch zero-hop encrypted UDP Fast-Lane receiver on its own OS thread.
                        let udp_inj = injector_arc.clone();
                        let udp_inj_abs = injector_arc.clone();
                        let udp_paused = eng.paused_atomic.clone();
                        let udp_paused_abs = eng.paused_atomic.clone();
                        let udp_eng_rel = eng.clone();
                        let udp_eng_abs = eng.clone();
                        let udp_ctrl_rel = ctrl_tx.clone();
                        let udp_ctrl_abs = ctrl_tx.clone();
                        let udp_eng_ready = eng.clone();
                        let udp_stop = conn_stop_rx.clone();
                        let udp_rt = tokio::runtime::Handle::current();
                        let udp_client = UdpFastClient::start(
                            host_udp_addr,
                            udp_keys,
                            move |dx, dy| {
                                if !udp_paused.load(Ordering::Relaxed) {
                                    let failed = udp_inj
                                        .inject(InputEvent::MouseMoveRel { dx, dy }, false)
                                        .is_err();
                                    if failed {
                                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                                    }
                                    udp_eng_rel.maybe_check_client_uipi(&udp_ctrl_rel, failed);
                                }
                            },
                            move |norm_x, norm_y| {
                                if !udp_paused_abs.load(Ordering::Relaxed) {
                                    let failed = udp_inj_abs
                                        .inject(InputEvent::MouseMoveAbs { norm_x, norm_y }, false)
                                        .is_err();
                                    if failed {
                                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                                    }
                                    udp_eng_abs.maybe_check_client_uipi(&udp_ctrl_abs, failed);
                                }
                            },
                            move || {
                                let e = udp_eng_ready.clone();
                                let stop = udp_stop.clone();
                                udp_rt.spawn(async move {
                                    {
                                        let mut g = e.inner.write();
                                        if *stop.borrow() || g.role != DeviceRole::Client {
                                            return;
                                        }
                                        g.client_udp_active = true;
                                    }
                                    e.push_log("udp.active", "info", "已激活加密 UDP 超低延迟鼠标快车道");
                                    e.emit_snapshot().await;
                                });
                            },
                        )
                        .inspect_err(|error| tracing::warn!(target: "crosslink_audit", event = "udp.fallback", error = %error))
                        .ok()
                        .map(Arc::new);
                        *eng.client_udp_handle.write() = udp_client.clone();

                        let initial_outputs = if conn.desktop_capable && cfg!(windows) {
                            crosslink_input::desktop_outputs()
                        } else {
                            Vec::new()
                        };
                        let (local_mac, auto_granted, initial_screen_update) = {
                            let mut g = eng.inner.write();
                            g.client_connected_host = Some(host_name.clone());
                            g.client_host_device_id = Some(host_id.clone());
                            g.client_status_message = format!("已连接到 {host_name}");
                            g.client_control_tx = Some(ctrl_tx.clone());
                            g.grant_id = Uuid::new_v4().to_string();
                            g.sender.capable = conn.desktop_capable && cfg!(windows);
                            let mut auto_granted = false;
                            let mut initial_screen_update: Option<ScreenInfo> = None;
                            if g.sender.capable {
                                g.sender.status = Some(status_tx.clone());
                                if let Some(screen) = desktop::screen_info_from_outputs(&initial_outputs) {
                                    if g.local_screen != screen {
                                        g.local_screen = screen.clone();
                                        initial_screen_update = Some(screen);
                                    }
                                    g.sender.outputs = initial_outputs;
                                } else {
                                    g.sender.outputs.clear();
                                }
                                if g.config.is_desktop_auto_allowed(&host_id)
                                    && g.desktop_outputs_ready()
                                {
                                    g.sender.allowed = true;
                                    auto_granted = true;
                                }
                                if g.report_desktop().is_err() {
                                    tracing::warn!("未能报告无屏模式状态");
                                }
                            }
                            g.client_bulk_tx = Some(bulk_tx);
                            g.client_udp_active = udp_client
                                .as_ref()
                                .map(|u| u.is_active())
                                .unwrap_or(false);
                            (g.local_mac_address.clone(), auto_granted, initial_screen_update)
                        };
                        if let Some(screen) = initial_screen_update {
                            let _ = ctrl_tx.try_send(ControlMessage::ScreenUpdate(screen));
                        }
                        if auto_granted {
                            tracing::info!(
                                target: "crosslink_audit",
                                event = "desktop.auto_granted",
                                peer = audit::id(&host_id)
                            );
                            eng.push_log(
                                "desktop.auto_granted",
                                "info",
                                format!("已自动授权 {host_name} 的无屏桌面共享"),
                            );
                        }
                        if ctrl_tx.try_send(ControlMessage::PeerInfo {
                            mac_address: local_mac,
                            reserved: false,
                            virtual_display_supported: is_virtual_display_supported(),
                        }).is_err() {
                            tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                        }
                        permissions::report_permissions(ctrl_tx.clone(), conn_stop_rx.clone());
                        eng.push_log("host.connected", "info", format!("已加密连接主控端: {host_name} ({host_addr})"));
                        // Launch Client-side cross-screen file-drag watcher (enables Client -> Host dragging!).
                        {
                            let drag_eng = eng.clone();
                            let drag_rt = tokio::runtime::Handle::current();
                            let watcher = Arc::new(ClientFileDragWatcher::start(move |ev| {
                                let e = drag_eng.clone();
                                drag_rt.spawn(async move {
                                    match ev {
                                        ClientDragEvent::EdgeFileDragStart {
                                            edge,
                                            normalized_pos,
                                            paths,
                                        } => {
                                            e.handle_client_edge_file_drag_start(
                                                edge,
                                                normalized_pos,
                                                paths,
                                            )
                                            .await;
                                        }
                                        ClientDragEvent::LocalLeftButtonUp => {
                                            e.handle_client_local_file_drag_drop().await;
                                        }
                                    }
                                });
                            }));
                            if let Some(prev) = eng.client_file_drag_watcher.write().replace(watcher) {
                                prev.stop();
                            }
                            eng.sync_client_watcher_edges();
                        }
                        eng.emit_snapshot().await;

                        // Open paired BulkTransfer channel to Host (enables bidirectional file transfer & cross-screen drop)
                        let eng_bulk = eng.clone();
                        let bulk_host_addr = host_addr.clone();
                        let bulk_pin = pin.clone();
                        let bulk_host_name = host_name.clone();
                        let bulk_host_id = host_id.clone();
                        let mut bulk_stop = conn_stop_rx.clone();
                        tokio::spawn(async move {
                            let connection = tokio::select! {
                                biased;
                                _ = bulk_stop.changed() => return,
                                result = connect_handshake(
                                    &bulk_host_addr,
                                    ChannelKind::BulkTransfer,
                                    client_id,
                                    client_screen,
                                    &bulk_pin,
                                ) => result,
                            };
                            match connection {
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
                                                        BulkSendJob::ScreenFrame {
                                                            device_id,
                                                            monitor_index,
                                                            width,
                                                            height,
                                                            quality,
                                                            jpeg_bytes,
                                                        } => {
                                                            send_screen_frame_bulk(
                                                                &mut b_writer,
                                                                device_id,
                                                                monitor_index,
                                                                width,
                                                                height,
                                                                quality,
                                                                jpeg_bytes,
                                                            ).await
                                                        }
                                                        BulkSendJob::PinImage {
                                                            pin_id,
                                                            target_device_id,
                                                            origin_device_name,
                                                            logical_width,
                                                            logical_height,
                                                            scale,
                                                            opacity,
                                                            entry_edge,
                                                            normalized_pos,
                                                            carry_mode,
                                                            png_bytes,
                                                        } => {
                                                            send_pin_image_bulk(
                                                                &mut b_writer,
                                                                pin_id,
                                                                target_device_id,
                                                                origin_device_name,
                                                                logical_width,
                                                                logical_height,
                                                                scale,
                                                                opacity,
                                                                entry_edge,
                                                                normalized_pos,
                                                                carry_mode,
                                                                png_bytes,
                                                            ).await
                                                        }
                                                    };
                                                    if let Err(error) = res {
                                                        tracing::error!(target: "crosslink_audit", event = "bulk.send_failed", error = %error);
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
                                                                eng_bulk.push_log("files.received",
                                                                    "info",
                                                                    format!("已接收来自 {bulk_host_name} 的 {} 个文件", saved_paths.len()),
                                                                );
                                                                if !saved_paths.is_empty() {
                                                                    if let Err(error) = eng_bulk.clipboard.write_remote_files(&saved_paths) {
                                                                        tracing::warn!(target: "crosslink_audit", event = "clipboard.files_failed", error = %error);
                                                                    }
                                                                }
                                                                eng_bulk.emit_snapshot().await;
                                                            }
                                                            FileDropBehavior::SaveOnly => {
                                                                eng_bulk.push_log("files.received",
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
                                                    Ok(BulkReceivedItem::ScreenFrame {
                                                        device_id,
                                                        monitor_index,
                                                        width,
                                                        height,
                                                        quality,
                                                        jpeg_bytes,
                                                    }) => {
                                                        let data_url = format!(
                                                            "data:image/jpeg;base64,{}",
                                                            BASE64.encode(&jpeg_bytes)
                                                        );
                                                        let _ = eng_bulk.events_tx.send(
                                                            EngineEvent::ScreenFrame(ScreenFrameEvent {
                                                                device_id,
                                                                monitor_index,
                                                                width,
                                                                height,
                                                                quality,
                                                                data_url,
                                                            }),
                                                        );
                                                    }
                                                    Ok(BulkReceivedItem::PinImage {
                                                        pin_id,
                                                        target_device_id: _,
                                                        origin_device_name,
                                                        logical_width,
                                                        logical_height,
                                                        scale,
                                                        opacity,
                                                        entry_edge,
                                                        normalized_pos,
                                                        carry_mode,
                                                        png_bytes,
                                                    }) => {
                                                        eng_bulk.push_log("pin.received",
                                                            "info",
                                                            format!(
                                                                "收到来自 {} 的跨屏贴图（{}×{}）",
                                                                origin_device_name,
                                                                logical_width,
                                                                logical_height
                                                            ),
                                                        );
                                                        eng_bulk.emit_ui_action(UiActionEvent::OpenPin {
                                                            pin_id,
                                                            origin_device_name,
                                                            logical_width,
                                                            logical_height,
                                                            scale,
                                                            opacity,
                                                            entry_edge,
                                                            normalized_pos,
                                                            carry_mode,
                                                            png_bytes,
                                                        });
                                                    }
                                                    Err(error) => {
                                                        tracing::warn!(target: "crosslink_audit", event = "bulk.receive_failed", error = %error);
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    eng_bulk.push_log("bulk.connect_failed",
                                        "warn",
                                        format!("文件传输通道连接失败: {err}"),
                                    );
                                }
                            }
                        });

                        // Control writer task
                        let write_peer = host_id.clone();
                        let mut writer = conn.writer;
                        let mut w_stop = conn_stop_rx.clone();
                        tokio::spawn(async move {
                            loop {
                                tokio::select! {
                                    _ = w_stop.changed() => {
                                        if *w_stop.borrow() { break; }
                                    }
                                    Ok(()) = status_rx.changed(), if conn.desktop_capable && cfg!(windows) => {
                                        let status = *status_rx.borrow_and_update();
                                        let message = ControlMessage::DesktopStatus(status);
                                        let sent = tokio::time::timeout(Duration::from_secs(2), writer.send(&message)).await;
                                        if !matches!(sent, Ok(Ok(()))) {
                                            tracing::warn!("工作机状态发送失败，关闭连接");
                                            break;
                                        }
                                    }
                                    msg = ctrl_rx.recv() => {
                                        match msg {
                                            Some(m) => {
                                                audit::control(&m, "send", &write_peer);
                                                if let Err(error) = writer.send(&m).await {
                                                    tracing::warn!(target: "crosslink_audit", event = "control.send_failed", error = %error);
                                                    break;
                                                }
                                            }
                                            None => break,
                                        }
                                    }
                                }
                            }
                        });

                        // Zero-HoL Control reader loop: latency-critical Input/Enter/Leave/Ping run inline,
                        // while heavy messages (Clipboard, FileDrag, Topology, Handoff) spawn.
                        let mut reader = conn.reader;
                        let mut display_probe = tokio::time::interval(Duration::from_secs(2));
                        display_probe
                            .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        display_probe.tick().await;
                        loop {
                            tokio::select! {
                                _ = shutdown_rx.changed() => {
                                    if *shutdown_rx.borrow() { break; }
                                }
                                _ = display_probe.tick(), if conn.desktop_capable && cfg!(windows) => {
                                    let should_probe = {
                                        let g = eng.inner.read();
                                        g.role == DeviceRole::Client && g.sender.capable
                                    };
                                    if should_probe {
                                        let fresh_outputs = crosslink_input::desktop_outputs();
                                        let fallback_screen = fresh_outputs.is_empty().then(get_screen_info);
                                        let outcome = {
                                            let mut g = eng.inner.write();
                                            desktop::apply_client_desktop_outputs(
                                                &mut g,
                                                &host_id,
                                                fresh_outputs,
                                                fallback_screen,
                                            )
                                        };
                                        if outcome.changed {
                                            if let Some((tx, screen)) = outcome.screen_update {
                                                let _ = tx.try_send(ControlMessage::ScreenUpdate(screen));
                                            }
                                            if outcome.auto_granted {
                                                tracing::info!(
                                                    target: "crosslink_audit",
                                                    event = "desktop.auto_granted_delayed",
                                                    peer = audit::id(&host_id),
                                                    monitors = outcome.new_monitor_count
                                                );
                                                eng.push_log(
                                                    "desktop.auto_granted",
                                                    "info",
                                                    format!(
                                                        "检测到 {} 块显示器已就绪，已自动授权 {host_name} 的无屏桌面共享",
                                                        outcome.new_monitor_count
                                                    ),
                                                );
                                            } else if outcome.new_monitor_count > 0 {
                                                tracing::info!(
                                                    target: "crosslink_audit",
                                                    event = "desktop.outputs_synced",
                                                    peer = audit::id(&host_id),
                                                    monitors = outcome.new_monitor_count,
                                                    status = ?outcome.next_status
                                                );
                                                eng.push_log(
                                                    "desktop.outputs_synced",
                                                    "info",
                                                    format!(
                                                        "工作机显示输出已同步（{} 块显示器）",
                                                        outcome.new_monitor_count
                                                    ),
                                                );
                                            } else if outcome.prev_status != DesktopStatus::NoDisplay {
                                                tracing::warn!(
                                                    target: "crosslink_audit",
                                                    event = "desktop.outputs_lost",
                                                    peer = audit::id(&host_id)
                                                );
                                            }
                                            eng.emit_snapshot().await;
                                        }
                                    }
                                }
                                res = reader.recv::<ControlMessage>() => {
                                    match res {
                                        Ok(msg) => {
                                            eng.dispatch_client_incoming_control(
                                                &host_id,
                                                &host_name,
                                                msg,
                                                &ctrl_tx,
                                                &injector_arc,
                                            );
                                        }
                                        Err(error) => {
                                            tracing::warn!(target: "crosslink_audit", event = "control.receive_failed", error = %error);
                                            break;
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(u) = eng.client_udp_handle.write().take() {
                            u.stop();
                        }
                        if let Some(w) = eng.client_file_drag_watcher.write().take() {
                            w.stop();
                        }
                        if let Some(s) = eng.screen_streamer.write().take() {
                            s.stop();
                        }
                        eng.emit_ui_action(UiActionEvent::CloseSidecar);
                        eng.emit_overlay(OverlayEffectEvent::DragCursor {
                            visible: false,
                            norm_x: 0.5,
                            norm_y: 0.5,
                            file_count: 0,
                            summary: String::new(),
                            progress_pct: 0,
                            transfer_ready: false,
                            dropping: false,
                            target_kind: DropTargetKind::ReceiveDir,
                            target_label: String::new(),
                            target_path: None,
                        });
                        let _ = conn_stop_tx.send(true);
                        eng.client_host_uipi_capable.store(false, Ordering::Release);
                        eng.client_uipi_was_blocked.store(false, Ordering::Release);
                        if injector_arc.release_all().is_err() {
                            tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                        }
                        {
                            let mut g = eng.inner.write();
                            g.sender = desktop::Sender::default();
                            g.grant_id.clear();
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
                        if *shutdown_rx.borrow() {
                            break;
                        }
                        eng.push_log("host.disconnected", "warn", "与主控端断开连接");
                        eng.emit_snapshot().await;
                    }
                    Err(crosslink_net::NetError::Crypto(crosslink_net::crypto::CryptoError::AuthFailed)
                        | crosslink_net::NetError::Rejected(_)) => {
                        eng.pairing_rejected(&shutdown_rx).await;
                        break;
                    }
                    Err(err) => {
                        {
                            let mut g = eng.inner.write();
                            if g.role != DeviceRole::Client {
                                break;
                            }
                            g.client_status_message = format!("连接失败: {err}（3 秒后重试）");
                        }
                        eng.push_log("client.retry", "warn", format!("连接 {host_addr} 失败: {err}"));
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
        self.inner.write().session_task = Some(client_task);

        Ok(())
    }

    fn maybe_check_client_uipi(
        self: &Arc<Self>,
        reply_tx: &mpsc::Sender<ControlMessage>,
        high_priority: bool,
    ) {
        if cfg!(not(windows)) || crosslink_input::is_process_elevated() {
            return;
        }
        let now = now_epoch_ms();
        let interval_ms = if high_priority { 350 } else { 750 };
        let prev = self.client_uipi_last_check_ms.load(Ordering::Relaxed);
        if now.saturating_sub(prev) < interval_ms {
            return;
        }
        if self
            .client_uipi_last_check_ms
            .compare_exchange(prev, now, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let blocked = crosslink_input::is_foreground_elevated_blocked();
        self.handle_client_uipi_probe_result(reply_tx, blocked, now);
    }

    pub(crate) fn handle_client_uipi_probe_result(
        self: &Arc<Self>,
        reply_tx: &mpsc::Sender<ControlMessage>,
        blocked: bool,
        now_ms: u64,
    ) {
        if !blocked {
            self.client_uipi_was_blocked.store(false, Ordering::Release);
            return;
        }
        let was_blocked = self.client_uipi_was_blocked.swap(true, Ordering::AcqRel);
        let last_notice = self.client_uipi_last_notice_ms.load(Ordering::Relaxed);
        if was_blocked && now_ms.saturating_sub(last_notice) < 8_000 {
            return;
        }
        self.client_uipi_last_notice_ms
            .store(now_ms, Ordering::Relaxed);
        self.push_log(
            "input.uipi_blocked",
            "warn",
            "Windows 安全机制（UIPI）拦截：当前前台窗口以管理员权限运行（如任务管理器），本机被控端普通权限无法注入键鼠。请点击「以管理员身份重启」。",
        );
        self.emit_alert_overlay(OverlayEffectEvent::HandoffToast {
            from_device: "管理员窗口保护".to_string(),
            kind: "Windows UIPI 拦截".to_string(),
            preview: "当前前台为管理员窗口（如任务管理器），请在 CrossLink 点击「以管理员身份重启」"
                .to_string(),
        });
        if self.client_host_uipi_capable.load(Ordering::Acquire) {
            if reply_tx.try_send(ControlMessage::InputBlockedByUipi).is_err() {
                tracing::trace!(target: "crosslink_count", queue_full = 1u64);
            }
        }
    }

    /// Zero-HoL Client control dispatcher: Input, Enter, Leave, Ping, SonarPing execute inline
    /// with 0 `.await`s so clicks/keys/pings NEVER stall behind clipboard or file drag handling.
    fn dispatch_client_incoming_control(
        self: &Arc<Self>,
        host_id: &str,
        host_name: &str,
        msg: ControlMessage,
        reply_tx: &mpsc::Sender<ControlMessage>,
        injector: &Arc<Box<dyn crosslink_input::InputInjector>>,
    ) {
        audit::control(&msg, "receive", host_id);
        match msg {
            ControlMessage::DesktopStream(key) => self.desktop_request(reply_tx, key),
            ControlMessage::DesktopStreamMulti { key, count } => {
                self.desktop_request_multi(reply_tx, key, count)
            }
            ControlMessage::Input(ev) => {
                if self.paused_atomic.load(Ordering::Relaxed) {
                    return;
                }
                let high_priority = matches!(
                    ev,
                    InputEvent::MouseButton { pressed: true, .. }
                        | InputEvent::Key { pressed: true, .. }
                );
                let failed = injector.inject(ev, false).is_err();
                if failed {
                    tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                }
                self.maybe_check_client_uipi(reply_tx, high_priority || failed);
            }
            ControlMessage::Ping { timestamp_ms } => {
                if reply_tx.try_send(ControlMessage::Pong { timestamp_ms }).is_err() {
                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                }
            }
            ControlMessage::Enter {
                edge,
                normalized_pos,
            } => {
                if self.paused_atomic.load(Ordering::Relaxed) {
                    return;
                }
                if injector.warp_to_edge(edge, normalized_pos).is_err() {
                    tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                }
                let local_name = {
                    let mut g = self.inner.write();
                    g.client_is_focused = true;
                    g.config.device_name.clone()
                };
                self.emit_overlay(OverlayEffectEvent::EdgePortal {
                    edge,
                    normalized_pos,
                    target_name: local_name.clone(),
                    incoming: true,
                });
                let (nx, ny) = match edge {
                    Edge::Left => (0.04, normalized_pos),
                    Edge::Right => (0.96, normalized_pos),
                    Edge::Top => (normalized_pos, 0.04),
                    Edge::Bottom => (normalized_pos, 0.96),
                };
                self.emit_overlay(OverlayEffectEvent::CursorSonar {
                    norm_x: nx,
                    norm_y: ny,
                    label: local_name,
                });
                let eng = self.clone();
                tokio::spawn(async move {
                    eng.emit_snapshot().await;
                });
            }
            ControlMessage::Leave => {
                if injector.release_all().is_err() {
                    tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                }
                self.inner.write().client_is_focused = false;
                let eng = self.clone();
                tokio::spawn(async move {
                    eng.emit_snapshot().await;
                });
            }
            ControlMessage::SonarPing { norm_x, norm_y } => {
                let label = self.inner.read().config.device_name.clone();
                self.emit_overlay(OverlayEffectEvent::CursorSonar {
                    norm_x,
                    norm_y,
                    label,
                });
            }
            ControlMessage::SnipStart => {
                self.emit_ui_action(UiActionEvent::OpenSnip);
            }
            ControlMessage::PinCarryDrop { pin_id } => {
                self.emit_ui_action(UiActionEvent::PinCarryDropped { pin_id });
            }
            ControlMessage::EdgeDragProbe {
                edge,
                normalized_pos,
            } => {
                // 1) Immediately notify UI layer in case a floating Pin is being dragged on Client.
                self.emit_ui_action(UiActionEvent::PinEdgeProbe {
                    edge,
                    normalized_pos,
                });
                // 2) Simultaneously arm/check the Client OS edge file-drag watcher.
                if let Some(w) = self.client_file_drag_watcher.read().as_ref() {
                    w.probe_edge_now(edge, normalized_pos);
                }
            }
            ControlMessage::FileDragTargetUpdate {
                transfer_id,
                target,
            } => {
                self.apply_outgoing_drag_target_update(transfer_id, target);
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
                // Register incoming drag & warp cursor synchronously BEFORE spawning blocking target probe,
                // guaranteeing ordering even if FileDragDrop arrives a few milliseconds later.
                if injector.warp_to_edge(edge, normalized_pos).is_err() {
                    tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                }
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
                let local_name = {
                    let mut g = self.inner.write();
                    g.client_is_focused = true;
                    g.incoming_file_drag = Some(IncomingFileDrag {
                        transfer_id: transfer_id.clone(),
                        host_name: host_name.to_string(),
                        file_count,
                        summary: summary.clone(),
                        total_bytes,
                        transferred_bytes: 0,
                        dropped: false,
                        cancelled: false,
                        target: DropTargetInfo::default(),
                        drop_norm_pos: None,
                        reply_tx: Some(reply_tx.clone()),
                        saved_paths: None,
                        watch_local_lbutton: false,
                    });
                    g.config.device_name.clone()
                };
                self.emit_overlay(OverlayEffectEvent::EdgePortal {
                    edge,
                    normalized_pos,
                    target_name: local_name,
                    incoming: true,
                });
                let eng = self.clone();
                let rtx = reply_tx.clone();
                tokio::spawn(async move {
                    let initial_target = tokio::task::spawn_blocking(probe_drop_target_at_cursor)
                        .await
                        .unwrap_or_default();
                    {
                        let mut g = eng.inner.write();
                        if let Some(ref mut d) = g.incoming_file_drag {
                            if d.transfer_id == transfer_id {
                                d.target = initial_target.clone();
                            }
                        }
                    }
                    if rtx.try_send(ControlMessage::FileDragTargetUpdate {
                        transfer_id: transfer_id.clone(),
                        target: initial_target,
                    }).is_err() {
                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                    }
                    eng.spawn_incoming_drag_tracker(transfer_id, rtx, false);
                    eng.push_log("drag.incoming",
                        "info",
                        format!("正在跨屏拖入 {file_count} 个文件（{summary}），松开鼠标即可放入目标位置"),
                    );
                    eng.emit_snapshot().await;
                });
            }
            heavy => {
                let eng = self.clone();
                let hid = host_id.to_string();
                let hname = host_name.to_string();
                let rtx = reply_tx.clone();
                let inj = injector.clone();
                tokio::spawn(async move {
                    eng.handle_client_incoming_control_async(&hid, &hname, heavy, &rtx, &inj)
                        .await;
                });
            }
        }
    }

    async fn handle_client_incoming_control_async(
        self: &Arc<Self>,
        host_id: &str,
        host_name: &str,
        msg: ControlMessage,
        _reply_tx: &mpsc::Sender<ControlMessage>,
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
                self.sync_client_watcher_edges();
                self.emit_snapshot().await;
            }
            ControlMessage::ClipboardSync {
                content_hash,
                payload,
                ..
            } => {
                self.apply_incoming_clipboard(host_id, host_name, content_hash, payload, false)
                    .await;
            }
            ControlMessage::FileDragDrop { transfer_id } => {
                self.handle_incoming_file_drag_drop(transfer_id, Some(injector.clone()))
                    .await;
            }
            ControlMessage::FileDragCancel { transfer_id } => {
                self.handle_incoming_file_drag_cancel(transfer_id).await;
            }
            ControlMessage::RequestFileTransfer { transfer_id } => {
                let entries = self.inner.read().pending_offers.get(&transfer_id).cloned();
                let bulk_tx = self.inner.read().client_bulk_tx.clone();
                if let (Some(entries), Some(tx)) = (entries, bulk_tx) {
                    if let Err(error) = tx
                        .send(BulkSendJob::Files {
                            transfer_id,
                            entries,
                            drop_behavior: FileDropBehavior::SetClipboard,
                        })
                        .await {
                        tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                    }
                }
            }
            ControlMessage::PeerInfo { mac_address, .. } => {
                if let Some(mac) = mac_address {
                    let mut g = self.inner.write();
                    let ip = g
                        .config
                        .last_host_addr
                        .split(':')
                        .next()
                        .unwrap_or("")
                        .to_string();
                    g.config.upsert_remembered_peer(RememberedPeer {
                        device_id: host_id.to_string(),
                        device_name: host_name.to_string(),
                        os: OsKind::Unknown,
                        last_ip: ip,
                        mac_address: mac,
                        last_seen: now_hms(),
                    });
                    let _ = g.config.save_to(&self.config_file);
                }
            }
            ControlMessage::LockScreen => {
                self.push_log("lock.received", "warn", format!("收到主控端 {host_name} 的联动锁屏指令，立即锁屏"));
                if let Err(error) = lock_workstation() {
                    tracing::warn!(target: "crosslink_audit", event = "lock.failed", error = %error);
                }
            }
            ControlMessage::HandoffOpen {
                kind,
                content,
                from_device,
            } => {
                self.handle_incoming_handoff(kind, content, from_device).await;
            }
            ControlMessage::FileDragResult {
                transfer_id,
                success,
                file_count,
                summary,
                target_kind,
                destination_label,
                destination_path,
                note,
            } => {
                self.apply_outgoing_drag_result(
                    host_name,
                    transfer_id,
                    success,
                    file_count,
                    summary,
                    target_kind,
                    destination_label,
                    destination_path,
                    note,
                )
                .await;
            }
            ControlMessage::ScreenStreamControl {
                enabled,
                quality,
                monitor_index,
            } => {
                if let Some(old) = self.screen_streamer.write().take() {
                    old.stop();
                }
                // Old hosts can request a retired stream when closing a PiP window.
                if enabled && quality == StreamQuality::PipLive {
                    let local_id = self.inner.read().config.device_id.clone();
                    let bulk_tx_opt = self.inner.read().client_bulk_tx.clone();
                    if let Some(btx) = bulk_tx_opt {
                        let mon = monitor_index.unwrap_or(0);
                        let btx_gate = btx.clone();
                        let streamer = ScreenStreamer::start_gated(
                            mon,
                            quality,
                            move || btx_gate.capacity() >= 28,
                            move |frame| {
                                if btx.try_send(BulkSendJob::ScreenFrame {
                                    device_id: local_id.clone(),
                                    monitor_index: frame.monitor_index,
                                    width: frame.width,
                                    height: frame.height,
                                    quality,
                                    jpeg_bytes: frame.jpeg_bytes,
                                }).is_err() {
                                    tracing::trace!(target: "crosslink_count", frame_dropped = 1u64);
                                }
                            },
                        );
                        *self.screen_streamer.write() = Some(streamer);
                        self.push_log("preview.started",
                            "info",
                            format!("已开始向 {host_name} 推送画中画画面"),
                        );
                    }
                } else {
                    self.push_log("preview.stopped", "info", "已停止实时屏幕画面推送");
                }
            }
            ControlMessage::SidecarControl {
                enabled,
                width,
                height,
                ..
            } => {
                if enabled {
                    self.emit_ui_action(UiActionEvent::OpenSidecar {
                        host_name: host_name.to_string(),
                        width,
                        height,
                    });
                    self.push_log("sidecar.viewer_open",
                        "info",
                        format!("主控端 {host_name} 已开启 Sidecar 借屏扩展模式（{width}×{height}）"),
                    );
                } else {
                    self.emit_ui_action(UiActionEvent::CloseSidecar);
                    self.push_log("sidecar.viewer_close", "info", "已关闭 Sidecar 借屏扩展显示");
                }
            }
            _ => {}
        }
    }

    fn current_cursor_norm(&self) -> (f32, f32) {
        let (cx, cy) = get_cursor_position();
        let s = self.inner.read().local_screen.clone();
        let nx = ((cx - s.virtual_x) as f32 / s.virtual_width.max(1) as f32).clamp(0.0, 1.0);
        let ny = ((cy - s.virtual_y) as f32 / s.virtual_height.max(1) as f32).clamp(0.0, 1.0);
        (nx, ny)
    }

    pub fn set_client_file_drag_suppressed(&self, suppressed: bool) {
        if let Some(w) = self.client_file_drag_watcher.read().as_ref() {
            w.set_suppressed(suppressed);
        }
    }

    fn sync_client_watcher_edges(&self) {
        if let Some(w) = self.client_file_drag_watcher.read().as_ref() {
            let nb = self.connected_neighbor_edges();
            w.set_connected_edges([
                nb[0].is_some(),
                nb[1].is_some(),
                nb[2].is_some(),
                nb[3].is_some(),
            ]);
        }
    }

    fn apply_outgoing_drag_target_update(
        self: &Arc<Self>,
        transfer_id: String,
        target: DropTargetInfo,
    ) {
        let badge = {
            let mut g = self.inner.write();
            if let Some(ref mut d) = g.outgoing_file_drag {
                if d.transfer_id == transfer_id {
                    if d.target_kind != Some(target.kind) {
                        tracing::debug!(target: "crosslink_audit", event = "drag.target", transfer = audit::id(&transfer_id), target_kind = ?target.kind);
                    }
                    d.target_kind = Some(target.kind);
                    d.target_label = Some(target.display_label.clone());
                    let pct = if d.total_bytes > 0 {
                        ((d.transferred_bytes * 100) / d.total_bytes).min(100) as u8
                    } else {
                        100
                    };
                    Some((
                        format!(
                            "向 {} 拖入 {} 个文件 · {}",
                            d.target_device_name, d.file_count, d.summary
                        ),
                        pct,
                        target.display_label,
                        target.kind,
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((summary, progress_pct, target_label, target_kind)) = badge {
            self.emit_overlay(OverlayEffectEvent::DragBadge {
                visible: true,
                summary,
                progress_pct,
                target_label: Some(target_label),
                target_kind: Some(target_kind),
            });
            let eng = self.clone();
            tokio::spawn(async move {
                eng.emit_snapshot().await;
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_outgoing_drag_result(
        self: &Arc<Self>,
        peer_name: &str,
        transfer_id: String,
        success: bool,
        file_count: u32,
        summary: String,
        target_kind: DropTargetKind,
        destination_label: String,
        destination_path: Option<String>,
        note: Option<String>,
    ) {
        {
            let mut g = self.inner.write();
            if g.outgoing_file_drag
                .as_ref()
                .map(|d| d.transfer_id == transfer_id)
                .unwrap_or(false)
            {
                g.outgoing_file_drag = None;
            }
        }
        self.emit_overlay(OverlayEffectEvent::DragBadge {
            visible: false,
            summary: String::new(),
            progress_pct: 100,
            target_label: None,
            target_kind: None,
        });
        let title = if success {
            match target_kind {
                DropTargetKind::Directory => format!("已放入 {peer_name} 指定目录"),
                DropTargetKind::Desktop => format!("已放入 {peer_name} 桌面"),
                DropTargetKind::AppWindow => format!("已粘贴至 {peer_name} 目标窗口"),
                DropTargetKind::ReceiveDir => format!("已发送至 {peer_name} 接收目录"),
            }
        } else {
            format!("已安全备份至 {peer_name}")
        };
        let subtitle = if let Some(ref extra) = note {
            format!("{file_count} 项 ({summary}) · {extra}")
        } else {
            format!("{file_count} 项 ({summary}) → {destination_label}")
        };
        self.emit_overlay(OverlayEffectEvent::DragDropResult {
            success,
            norm_x: None,
            norm_y: None,
            title: title.clone(),
            subtitle: subtitle.clone(),
            destination_path,
            target_kind,
        });
        self.push_log("drag.confirmed",
            if success { "info" } else { "warn" },
            format!("{title}: {subtitle}"),
        );
        self.emit_snapshot().await;
    }

    /// Client -> Host outgoing cross-screen file drag triggered by `ClientFileDragWatcher`.
    async fn handle_client_edge_file_drag_start(
        self: &Arc<Self>,
        edge: Edge,
        normalized_pos: f32,
        paths: Vec<PathBuf>,
    ) {
        if self.paused_atomic.load(Ordering::Relaxed) {
            return;
        }
        let Ok(entries) = collect_transfer_entries(&paths) else {
            return;
        };
        if entries.is_empty() {
            return;
        }

        let edges = self.connected_neighbor_edges();
        let edge_idx = match edge {
            Edge::Left => 0,
            Edge::Right => 1,
            Edge::Top => 2,
            Edge::Bottom => 3,
        };
        let Some((target_id, target_name)) = edges[edge_idx].clone() else {
            return;
        };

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

        let (ctrl_tx, bulk_tx) = {
            let mut g = self.inner.write();
            if g.role != DeviceRole::Client {
                return;
            }
            let Some(ctx) = g.client_control_tx.clone() else {
                return;
            };
            let btx = g.client_bulk_tx.clone();
            g.outgoing_file_drag = Some(OutgoingFileDrag {
                transfer_id: transfer_id.clone(),
                target_device_id: target_id,
                target_device_name: target_name.clone(),
                file_count,
                summary: summary.clone(),
                total_bytes,
                transferred_bytes: 0,
                target_kind: None,
                target_label: None,
            });
            (ctx, btx)
        };

        let _ = ctrl_tx
            .send(ControlMessage::FileDragStart {
                transfer_id: transfer_id.clone(),
                files: offers,
                total_bytes,
                edge: edge.opposite(),
                normalized_pos,
            })
            .await;

        self.emit_overlay(OverlayEffectEvent::EdgePortal {
            edge,
            normalized_pos,
            target_name: target_name.clone(),
            incoming: false,
        });
        self.emit_overlay(OverlayEffectEvent::DragBadge {
            visible: true,
            summary: format!("向 {target_name} 拖入 {file_count} 个文件 · {summary}"),
            progress_pct: 0,
            target_label: None,
            target_kind: None,
        });
        self.push_log("drag.started",
            "info",
            format!("跨屏拖拽开始: 正在向 {target_name} 拖入 {file_count} 个文件 ({summary})"),
        );

        if let Some(btx) = bulk_tx {
            if let Err(error) = btx
                .send(BulkSendJob::Files {
                    transfer_id,
                    entries,
                    drop_behavior: FileDropBehavior::CrossScreenDrop,
                })
                .await {
                tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
            }
        }
        self.emit_snapshot().await;
    }

    /// Client released its own local mouse/trackpad button after initiating a Client -> Host file drag.
    async fn handle_client_local_file_drag_drop(self: &Arc<Self>) {
        let info = {
            let g = self.inner.read();
            if g.role != DeviceRole::Client {
                None
            } else {
                g.outgoing_file_drag
                    .as_ref()
                    .map(|d| d.transfer_id.clone())
                    .and_then(|tid| g.client_control_tx.clone().map(|tx| (tid, tx)))
            }
        };
        if let Some((transfer_id, tx)) = info {
            let _ = tx.send(ControlMessage::FileDragDrop { transfer_id }).await;
        }
    }

    /// Host receives a cross-screen `FileDragStart` initiated from a Client!
    /// If Host's shared mouse was controlling that Client, pulls cursor focus back to Host seamlessly
    /// while Host's physical LButton stays held down so the user can drop straight into any folder
    /// or app window on Host!
    #[allow(clippy::too_many_arguments)]
    fn handle_host_incoming_file_drag_start(
        self: &Arc<Self>,
        peer_id: &str,
        peer_name: &str,
        transfer_id: String,
        files: Vec<FileOfferEntry>,
        total_bytes: u64,
        edge: Edge,
        normalized_pos: f32,
    ) {
        if self.paused_atomic.load(Ordering::Relaxed) {
            return;
        }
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

        let (reply_tx, local_name, return_focus) = {
            let mut g = self.inner.write();
            let Some(peer_tx) = g.peers.get(peer_id).map(|p| p.control_tx.clone()) else {
                return;
            };
            let was_controlling =
                matches!(&g.active_target, ActiveTarget::Remote { device_id, .. } if device_id == peer_id);
            let ret = if was_controlling {
                let (rx, ry) = reentry_coords(&g.local_screen, edge, normalized_pos);
                g.close_view();
                g.active_target = ActiveTarget::Local;
                g.carrying_pin = None;
                Self::sync_udp_focus_locked(&g);
                Some((g.capture_handle.clone(), rx, ry))
            } else {
                None
            };
            g.incoming_file_drag = Some(IncomingFileDrag {
                transfer_id: transfer_id.clone(),
                host_name: peer_name.to_string(),
                file_count,
                summary: summary.clone(),
                total_bytes,
                transferred_bytes: 0,
                dropped: false,
                cancelled: false,
                target: DropTargetInfo::default(),
                drop_norm_pos: None,
                reply_tx: Some(peer_tx.clone()),
                saved_paths: None,
                watch_local_lbutton: ret.is_some(),
            });
            (peer_tx, g.config.device_name.clone(), ret)
        };

        let watch_local_lbutton = if let Some((cap_opt, rx, ry)) = return_focus {
            self.carrying_pin_active.store(false, Ordering::Release);
            self.remote_left_down.store(false, Ordering::Release);
            self.last_switch_ms.store(now_epoch_ms(), Ordering::Relaxed);
            self.bump_hot_version();
            if reply_tx.try_send(ControlMessage::Leave).is_err() {
                tracing::trace!(target: "crosslink_count", queue_full = 1u64);
            }
            if let Some(cap) = cap_opt {
                cap.exit_remote_mode(rx, ry);
            }
            self.broadcast_topology_sync();
            true
        } else {
            false
        };

        self.emit_overlay(OverlayEffectEvent::EdgePortal {
            edge,
            normalized_pos,
            target_name: local_name,
            incoming: true,
        });

        let eng = self.clone();
        let rtx = reply_tx.clone();
        tokio::spawn(async move {
            let initial_target = tokio::task::spawn_blocking(probe_drop_target_at_cursor)
                .await
                .unwrap_or_default();
            {
                let mut g = eng.inner.write();
                if let Some(ref mut d) = g.incoming_file_drag {
                    if d.transfer_id == transfer_id {
                        d.target = initial_target.clone();
                    }
                }
            }
            if rtx.try_send(ControlMessage::FileDragTargetUpdate {
                transfer_id: transfer_id.clone(),
                target: initial_target,
            }).is_err() {
                tracing::trace!(target: "crosslink_count", queue_full = 1u64);
            }
            eng.spawn_incoming_drag_tracker(transfer_id, rtx, watch_local_lbutton);
            eng.push_log("drag.incoming",
                "info",
                format!("正在从对端跨屏拖入 {file_count} 个文件（{summary}），松开鼠标即可放入目标位置"),
            );
            eng.emit_snapshot().await;
        });
    }

    async fn handle_incoming_file_drag_drop(
        self: &Arc<Self>,
        transfer_id: String,
        injector: Option<Arc<Box<dyn InputInjector>>>,
    ) {
        let drop_norm = self.current_cursor_norm();
        let drop_target = tokio::task::spawn_blocking(probe_drop_target_at_cursor)
            .await
            .unwrap_or_default();

        let ready_delivery = {
            let mut g = self.inner.write();
            if let Some(ref mut drag) = g.incoming_file_drag {
                if drag.transfer_id == transfer_id && !drag.dropped {
                    drag.dropped = true;
                    drag.drop_norm_pos = Some(drop_norm);
                    drag.target = drop_target.clone();
                    if let Some((dest_dir, saved_paths)) = drag.saved_paths.take() {
                        let fc = drag.file_count;
                        let sum = drag.summary.clone();
                        let rtx = drag.reply_tx.clone();
                        g.incoming_file_drag = None;
                        Some((
                            dest_dir,
                            saved_paths,
                            fc,
                            sum,
                            drop_target,
                            Some(drop_norm),
                            rtx,
                        ))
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
        if let Some((dest_dir, saved_paths, file_count, summary, target, norm_pos, rtx)) =
            ready_delivery
        {
            self.deliver_cross_screen_drop(
                transfer_id,
                dest_dir,
                saved_paths,
                file_count,
                summary,
                target,
                norm_pos,
                rtx,
                injector,
            )
            .await;
        } else {
            self.push_log("drag.waiting", "info", "已松开鼠标，等待文件传输完成后自动写入目标位置...");
            self.emit_snapshot().await;
        }
    }

    async fn handle_incoming_file_drag_cancel(self: &Arc<Self>, transfer_id: String) {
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
            self.emit_overlay(OverlayEffectEvent::DragCursor {
                visible: false,
                norm_x: 0.5,
                norm_y: 0.5,
                file_count: 0,
                summary: String::new(),
                progress_pct: 0,
                transfer_ready: false,
                dropping: false,
                target_kind: DropTargetKind::ReceiveDir,
                target_label: String::new(),
                target_path: None,
            });
            self.push_log("drag.cancelled", "info", "已取消跨屏文件拖拽");
            self.emit_snapshot().await;
        }
    }

    /// Lightweight 30Hz tracker that powers the cursor-following Drop Ghost card and live hovered
    /// folder/app detection on BOTH Client (Host -> Client drag) and Host (Client -> Host drag).
    /// When `watch_local_lbutton` is true (Host pulled focus back during a Client -> Host drag),
    /// releasing Host's physical left mouse button automatically triggers the precision folder drop!
    fn spawn_incoming_drag_tracker(
        self: &Arc<Self>,
        transfer_id: String,
        reply_tx: mpsc::Sender<ControlMessage>,
        watch_local_lbutton: bool,
    ) {
        let eng = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(33));
            let started_at = Instant::now();
            let mut saw_local_lbutton = watch_local_lbutton && is_left_button_down();
            let mut local_drop_triggered = false;
            let mut last_probe = Instant::now() - Duration::from_secs(1);
            let mut last_probe_pos: (i32, i32) = (i32::MIN, i32::MIN);
            let mut last_sent_target: Option<DropTargetInfo> = None;
            let mut last_emitted_sig: Option<(i32, i32, u8, bool, bool, String)> = None;

            loop {
                ticker.tick().await;

                if watch_local_lbutton && !local_drop_triggered {
                    let down = is_left_button_down();
                    if down {
                        saw_local_lbutton = true;
                    } else if saw_local_lbutton || started_at.elapsed() >= Duration::from_millis(160) {
                        local_drop_triggered = true;
                        let inj = eng.host_injector.read().clone();
                        eng.handle_incoming_file_drag_drop(transfer_id.clone(), inj)
                            .await;
                    }
                }

                let state_opt = {
                    let g = eng.inner.read();
                    g.incoming_file_drag.as_ref().and_then(|d| {
                        if d.transfer_id == transfer_id && !d.cancelled {
                            let pct = if d.saved_paths.is_some() {
                                100
                            } else if d.total_bytes > 0 {
                                ((d.transferred_bytes * 100) / d.total_bytes).min(99) as u8
                            } else {
                                100
                            };
                            Some((
                                d.file_count,
                                d.summary.clone(),
                                pct,
                                d.saved_paths.is_some(),
                                d.dropped,
                                d.drop_norm_pos,
                                d.target.clone(),
                                g.local_screen.clone(),
                            ))
                        } else {
                            None
                        }
                    })
                };

                let Some((
                    file_count,
                    summary,
                    progress_pct,
                    transfer_ready,
                    dropping,
                    drop_norm_pos,
                    mut target,
                    screen,
                )) = state_opt
                else {
                    // Drag finished or cancelled -> ensure cursor ghost is dismissed cleanly.
                    eng.emit_overlay(OverlayEffectEvent::DragCursor {
                        visible: false,
                        norm_x: 0.5,
                        norm_y: 0.5,
                        file_count: 0,
                        summary: String::new(),
                        progress_pct: 0,
                        transfer_ready: false,
                        dropping: false,
                        target_kind: DropTargetKind::ReceiveDir,
                        target_label: String::new(),
                        target_path: None,
                    });
                    break;
                };

                let (norm_x, norm_y) = if let Some((dnx, dny)) = drop_norm_pos {
                    (dnx, dny)
                } else {
                    let (cx, cy) = get_cursor_position();
                    let moved = (cx - last_probe_pos.0).abs() + (cy - last_probe_pos.1).abs() > 10;
                    if !dropping
                        && (last_probe.elapsed() >= Duration::from_millis(140)
                            || (moved && last_probe.elapsed() >= Duration::from_millis(75)))
                    {
                        last_probe = Instant::now();
                        last_probe_pos = (cx, cy);
                        if let Ok(probed) = tokio::task::spawn_blocking(probe_drop_target_at_cursor).await {
                            target = probed.clone();
                            {
                                let mut g = eng.inner.write();
                                if let Some(ref mut d) = g.incoming_file_drag {
                                    if d.transfer_id == transfer_id && !d.dropped {
                                        d.target = probed.clone();
                                    }
                                }
                            }
                            if last_sent_target.as_ref() != Some(&probed) {
                                last_sent_target = Some(probed.clone());
                                if reply_tx.try_send(ControlMessage::FileDragTargetUpdate {
                                    transfer_id: transfer_id.clone(),
                                    target: probed,
                                }).is_err() {
                                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                                }
                            }
                        }
                    }
                    let nx = ((cx - screen.virtual_x) as f32 / screen.virtual_width.max(1) as f32)
                        .clamp(0.0, 1.0);
                    let ny = ((cy - screen.virtual_y) as f32 / screen.virtual_height.max(1) as f32)
                        .clamp(0.0, 1.0);
                    (nx, ny)
                };

                let sig = (
                    (norm_x * 1000.0).round() as i32,
                    (norm_y * 1000.0).round() as i32,
                    progress_pct,
                    transfer_ready,
                    dropping,
                    target.display_label.clone(),
                );
                if last_emitted_sig.as_ref() != Some(&sig) {
                    last_emitted_sig = Some(sig);
                    eng.emit_overlay(OverlayEffectEvent::DragCursor {
                        visible: true,
                        norm_x,
                        norm_y,
                        file_count,
                        summary,
                        progress_pct,
                        transfer_ready,
                        dropping,
                        target_kind: target.kind,
                        target_label: target.display_label,
                        target_path: target.directory_path,
                    });
                }
            }
        });
    }

    async fn on_cross_screen_drag_files_ready(
        self: &Arc<Self>,
        transfer_id: String,
        dest_dir: PathBuf,
        saved_paths: Vec<PathBuf>,
    ) {
        let delivery = {
            let mut g = self.inner.write();
            if let Some(ref mut drag) = g.incoming_file_drag {
                if drag.transfer_id == transfer_id {
                    if drag.cancelled {
                        g.incoming_file_drag = None;
                        return;
                    }
                    if drag.dropped {
                        let fc = drag.file_count;
                        let sum = drag.summary.clone();
                        let target = drag.target.clone();
                        let norm_pos = drag.drop_norm_pos;
                        let rtx = drag.reply_tx.clone();
                        g.incoming_file_drag = None;
                        Some((fc, sum, target, norm_pos, rtx))
                    } else {
                        // Fast LAN transfer completed BEFORE user released left mouse button:
                        // hold paths until `FileDragDrop` arrives!
                        drag.transferred_bytes = drag.total_bytes;
                        drag.saved_paths = Some((dest_dir.clone(), saved_paths.clone()));
                        None
                    }
                } else {
                    None
                }
            } else {
                // Fallback: if drag metadata already cleared, still put onto clipboard safely.
                if !saved_paths.is_empty() {
                    if let Err(error) = self.clipboard.write_remote_files(&saved_paths) {
                        tracing::warn!(target: "crosslink_audit", event = "clipboard.files_failed", error = %error);
                    }
                }
                self.push_log("drag.received",
                    "info",
                    format!("已接收跨屏拖入的 {} 个文件（已存入接收目录与剪贴板）", saved_paths.len()),
                );
                None
            }
        };

        if let Some((file_count, summary, target, norm_pos, rtx)) = delivery {
            let inj = self
                .client_injector
                .read()
                .clone()
                .or_else(|| self.host_injector.read().clone());
            self.deliver_cross_screen_drop(
                transfer_id,
                dest_dir,
                saved_paths,
                file_count,
                summary,
                target,
                norm_pos,
                rtx,
                inj,
            )
            .await;
        } else {
            self.emit_snapshot().await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn deliver_cross_screen_drop(
        self: &Arc<Self>,
        transfer_id: String,
        dest_dir: PathBuf,
        saved_paths: Vec<PathBuf>,
        file_count: u32,
        summary: String,
        target: DropTargetInfo,
        drop_norm_pos: Option<(f32, f32)>,
        reply_tx: Option<mpsc::Sender<ControlMessage>>,
        injector: Option<Arc<Box<dyn InputInjector>>>,
    ) {
        tracing::info!(target: "crosslink_audit", event = "drag.deliver", transfer = audit::id(&transfer_id), file_count, target_kind = ?target.kind);
        // Dismiss the live cursor ghost immediately before firing the completion ripple/toast.
        self.emit_overlay(OverlayEffectEvent::DragCursor {
            visible: false,
            norm_x: 0.5,
            norm_y: 0.5,
            file_count: 0,
            summary: String::new(),
            progress_pct: 100,
            transfer_ready: true,
            dropping: false,
            target_kind: target.kind,
            target_label: String::new(),
            target_path: None,
        });

        if saved_paths.is_empty() {
            self.emit_snapshot().await;
            return;
        }
        let top_paths = resolve_top_level_paths(&dest_dir, &saved_paths);
        let item_count = top_paths.len().max(1) as u32;
        let display_count = file_count.max(item_count);
        let cb = self.clipboard.clone();
        let dest_dir_clone = dest_dir.clone();

        struct DeliveryOutcome {
            success: bool,
            target_kind: DropTargetKind,
            destination_label: String,
            destination_path: Option<String>,
            final_paths: Vec<PathBuf>,
            title: String,
            subtitle: String,
            note: Option<String>,
            log_msg: String,
        }

        let summary_for_task = summary.clone();
        let outcome = tokio::task::spawn_blocking(move || -> DeliveryOutcome {
            // 1. Direct-to-Directory / Desktop copy (open Finder / File Explorer folder OR Desktop!)
            if matches!(target.kind, DropTargetKind::Directory | DropTargetKind::Desktop) {
                if let Some(ref dir_str) = target.directory_path {
                    let target_dir = PathBuf::from(dir_str);
                    if target_dir.is_dir() {
                        let mut placed_paths = Vec::new();
                        let mut first_err: Option<String> = None;
                        for src in &top_paths {
                            match copy_entry_to_dir(src, &target_dir) {
                                Ok(dst) => placed_paths.push(dst),
                                Err(err) => {
                                    if first_err.is_none() {
                                        first_err = Some(err.to_string());
                                    }
                                }
                            }
                        }
                        if !placed_paths.is_empty() {
                            // Also mirror final landed paths onto OS clipboard as convenient backup.
                            if let Err(error) = cb.write_remote_files(&placed_paths) {
                                tracing::warn!(target: "crosslink_audit", event = "clipboard.files_failed", error = %error);
                            }
                            let short_dir = shorten_display_path(&target_dir);
                            let (title, log_prefix) = if target.kind == DropTargetKind::Desktop {
                                ("✓ 跨屏拖放成功 · 已放入桌面".to_string(), "已直接放入桌面")
                            } else {
                                (
                                    format!("✓ 跨屏拖放成功 · 已放入目录 {short_dir}"),
                                    "已直接放入打开的文件夹",
                                )
                            };
                            let subtitle = format!("{display_count} 项 ({summary_for_task})");
                            return DeliveryOutcome {
                                success: true,
                                target_kind: target.kind,
                                destination_label: if target.kind == DropTargetKind::Desktop {
                                    "桌面 (Desktop)".to_string()
                                } else {
                                    short_dir.clone()
                                },
                                destination_path: Some(target_dir.to_string_lossy().to_string()),
                                final_paths: placed_paths,
                                title,
                                subtitle,
                                note: None,
                                log_msg: format!(
                                    "跨屏拖放成功：{log_prefix}（{dir_str}，共 {display_count} 项）"
                                ),
                            };
                        } else if let Some(err) = first_err {
                            // Target directory was not writable (e.g. /System or C:\Windows) -> safe fallback!
                            if let Err(error) = cb.write_remote_files(&top_paths) {
                                tracing::warn!(target: "crosslink_audit", event = "clipboard.files_failed", error = %error);
                            }
                            let short_recv = shorten_display_path(&dest_dir_clone);
                            let note = format!("目标目录无写入权限（{err}），已安全保存至 {short_recv} 并复制到剪贴板");
                            return DeliveryOutcome {
                                success: false,
                                target_kind: DropTargetKind::ReceiveDir,
                                destination_label: short_recv,
                                destination_path: Some(dest_dir_clone.to_string_lossy().to_string()),
                                final_paths: top_paths,
                                title: "目标目录只读 · 已安全备份至接收目录".to_string(),
                                subtitle: format!("{display_count} 项 ({summary_for_task}) · 按粘贴键可直接粘贴"),
                                note: Some(note.clone()),
                                log_msg: format!("跨屏拖放回退：{note}"),
                            };
                        }
                    }
                }
            }

            // 2. Cursor is over a non-file-manager app window (WeChat, Chrome, VS Code, Notes, etc.)
            //    -> focus that exact window under the cursor, write native OS file clipboard, and inject Cmd+V / Ctrl+V!
            let cb_res = cb.write_remote_files(&top_paths);
            if target.kind == DropTargetKind::AppWindow {
                focus_window_under_cursor();
                std::thread::sleep(Duration::from_millis(65));

                if let Some(inj) = injector {
                    let mod_key = if OsKind::current() == OsKind::MacOS {
                        KeyCode::MetaLeft
                    } else {
                        KeyCode::ControlLeft
                    };
                    if inj.inject(
                        InputEvent::Key {
                            code: mod_key,
                            pressed: true,
                        },
                        false,
                    ).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                    if inj.inject(
                        InputEvent::Key {
                            code: KeyCode::KeyV,
                            pressed: true,
                        },
                        false,
                    ).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                    std::thread::sleep(Duration::from_millis(24));
                    if inj.inject(
                        InputEvent::Key {
                            code: KeyCode::KeyV,
                            pressed: false,
                        },
                        false,
                    ).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                    if inj.inject(
                        InputEvent::Key {
                            code: mod_key,
                            pressed: false,
                        },
                        false,
                    ).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                }

                let app_label = if target.display_label.is_empty() {
                    "当前窗口".to_string()
                } else {
                    target.display_label.clone()
                };
                let ok = cb_res.is_ok();
                let note = if ok {
                    "已自动粘贴至目标窗口，并同步备份于接收目录与剪贴板".to_string()
                } else {
                    "写入系统文件剪贴板失败，文件已安全保存于接收目录".to_string()
                };
                return DeliveryOutcome {
                    success: ok,
                    target_kind: DropTargetKind::AppWindow,
                    destination_label: app_label.clone(),
                    destination_path: Some(dest_dir_clone.to_string_lossy().to_string()),
                    final_paths: top_paths,
                    title: if ok {
                        format!("✓ 已粘贴至 {app_label}")
                    } else {
                        "文件已保存至接收目录".to_string()
                    },
                    subtitle: format!("{display_count} 项 ({summary_for_task}) · {note}"),
                    note: Some(note),
                    log_msg: format!(
                        "跨屏拖放成功：已聚焦并自动粘贴至 {app_label}（共 {display_count} 项）"
                    ),
                };
            }

            // 3. ReceiveDir fallback
            let short_recv = shorten_display_path(&dest_dir_clone);
            DeliveryOutcome {
                success: true,
                target_kind: DropTargetKind::ReceiveDir,
                destination_label: short_recv.clone(),
                destination_path: Some(dest_dir_clone.to_string_lossy().to_string()),
                final_paths: top_paths,
                title: format!("✓ 跨屏接收成功 · 已保存至 {short_recv}"),
                subtitle: format!("{display_count} 项 ({summary_for_task}) · 同时已复制至剪贴板"),
                note: None,
                log_msg: format!("跨屏拖放完成：已保存至接收目录 {short_recv}（共 {display_count} 项）"),
            }
        })
        .await;

        match outcome {
            Ok(res) => {
                // Update TransferProgress saved_paths so Transfer History links directly to the final folder!
                {
                    let mut g = self.inner.write();
                    if let Some(tr) = g.transfers.get_mut(&transfer_id) {
                        tr.saved_paths = res
                            .final_paths
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect();
                    }
                }
                self.emit_overlay(OverlayEffectEvent::DragDropResult {
                    success: res.success,
                    norm_x: drop_norm_pos.map(|p| p.0),
                    norm_y: drop_norm_pos.map(|p| p.1),
                    title: res.title,
                    subtitle: res.subtitle,
                    destination_path: res.destination_path.clone(),
                    target_kind: res.target_kind,
                });
                if let Some(tx) = reply_tx {
                    if tx.try_send(ControlMessage::FileDragResult {
                        transfer_id,
                        success: res.success,
                        file_count: display_count,
                        summary,
                        target_kind: res.target_kind,
                        destination_label: res.destination_label,
                        destination_path: res.destination_path,
                        note: res.note,
                    }).is_err() {
                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                    }
                }
                self.push_log("drag.delivered", if res.success { "info" } else { "warn" }, res.log_msg);
            }
            Err(err) => {
                self.push_log("drag.task_failed", "warn", format!("跨屏拖放任务异常: {err}"));
            }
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
        if self.paused_atomic.load(Ordering::Acquire) {
            return;
        }
        let cfg = self.inner.read().config.clone();
        match payload {
            ClipboardPayload::Text(text) => {
                tracing::debug!(target: "crosslink_audit", event = "clipboard.incoming", kind = "text", bytes = text.len());
                if !cfg.clipboard_sync_text {
                    return;
                }
                let size_bytes = text.len() as u64;
                let preview: String = text.chars().take(80).collect();
                if let Err(err) = self.clipboard.write_remote_text(&text, content_hash) {
                    self.push_log("clipboard.text_failed", "warn", format!("写入剪贴板文本失败: {err}"));
                } else {
                    tracing::info!(target: "crosslink_audit", event = "clipboard.applied", kind = "text", peer = audit::id(sender_id), bytes = size_bytes);
                    let ts = now_hms();
                    self.inner.write().vault.record_text(
                        ts.clone(),
                        sender_name.to_string(),
                        text,
                        content_hash,
                    );
                    self.push_clipboard_history(ClipboardHistoryEntry {
                        id: Uuid::new_v4().to_string(),
                        timestamp: ts,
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
                tracing::debug!(target: "crosslink_audit", event = "clipboard.incoming", kind = "image", width, height, bytes = data.len());
                if !cfg.clipboard_sync_image {
                    return;
                }
                let size_bytes = data.len() as u64;
                let write_data = data.clone();
                let cb_ref = self.clipboard.clone();
                let write_res = tokio::task::spawn_blocking(move || {
                    let wr = cb_ref.write_remote_image_png(&write_data, content_hash);
                    let thumb = if wr.is_ok() {
                        make_png_thumbnail_data_url(&write_data)
                    } else {
                        None
                    };
                    (wr, thumb)
                })
                .await;
                match write_res {
                    Ok((Ok(()), thumb)) => {
                        tracing::info!(target: "crosslink_audit", event = "clipboard.applied", kind = "image", peer = audit::id(sender_id), bytes = size_bytes);
                        let ts = now_hms();
                        let disk_job = {
                            let mut g = self.inner.write();
                            g.vault.record_image_with_thumb(
                                ts.clone(),
                                sender_name.to_string(),
                                width,
                                height,
                                data,
                                thumb,
                                content_hash,
                            );
                            g.vault.prepare_disk_payload()
                        };
                        if let Some((path, json)) = disk_job {
                            tokio::task::spawn_blocking(move || {
                                ClipboardVault::write_disk_payload(path, json);
                            });
                        }
                        self.push_clipboard_history(ClipboardHistoryEntry {
                            id: Uuid::new_v4().to_string(),
                            timestamp: ts,
                            source_device: sender_name.to_string(),
                            kind: ClipboardEntryKind::Image,
                            summary: format!("图片 {width}×{height}"),
                            size_bytes,
                            transfer_id: None,
                        });
                        self.emit_snapshot().await;
                    }
                    Ok((Err(err), _)) => {
                        self.push_log("clipboard.image_failed", "warn", format!("写入剪贴板图片失败: {err}"));
                    }
                    Err(err) => {
                        self.push_log("clipboard.task_failed", "warn", format!("图片剪贴板处理任务异常: {err}"));
                    }
                }
            }
            ClipboardPayload::FileOffer {
                transfer_id,
                files,
                total_bytes,
            } => {
                tracing::debug!(target: "crosslink_audit", event = "clipboard.incoming", kind = "files", transfer = audit::id(&transfer_id), bytes = total_bytes, files = files.len());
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
                let ts = now_hms();
                self.inner.write().vault.record_files(
                    ts.clone(),
                    sender_name.to_string(),
                    summary.clone(),
                    Vec::new(),
                    total_bytes,
                    content_hash,
                );
                self.push_clipboard_history(ClipboardHistoryEntry {
                    id: Uuid::new_v4().to_string(),
                    timestamp: ts,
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

            // Record local clipboard item into Unified Clipboard Vault even before peers connect.
            let local_label = format!("{local_name} (本机)");
            let ts = now_hms();
            match &item {
                LocalClipboardItem::Text { text, hash } => {
                    tracing::debug!(target: "crosslink_audit", event = "clipboard.local", kind = "text", bytes = text.len());
                    engine.inner.write().vault.record_text(
                        ts.clone(),
                        local_label.clone(),
                        text.clone(),
                        *hash,
                    );
                }
                LocalClipboardItem::ImagePng {
                    width,
                    height,
                    png_bytes,
                    hash,
                } => {
                    tracing::debug!(target: "crosslink_audit", event = "clipboard.local", kind = "image", bytes = png_bytes.len());
                    // Generate compact JPEG thumbnail BEFORE acquiring inner write lock!
                    let thumb = make_png_thumbnail_data_url(png_bytes);
                    let disk_job = {
                        let mut g = engine.inner.write();
                        g.vault.record_image_with_thumb(
                            ts.clone(),
                            local_label.clone(),
                            *width,
                            *height,
                            png_bytes.clone(),
                            thumb,
                            *hash,
                        );
                        g.vault.prepare_disk_payload()
                    };
                    if let Some((path, json)) = disk_job {
                        rt.spawn_blocking(move || {
                            ClipboardVault::write_disk_payload(path, json);
                        });
                    }
                }
                LocalClipboardItem::Files { paths, hash } => {
                    tracing::debug!(target: "crosslink_audit", event = "clipboard.local", kind = "files", files = paths.len());
                    let path_strs: Vec<String> = paths
                        .iter()
                        .map(|p| p.to_string_lossy().to_string())
                        .collect();
                    engine.inner.write().vault.record_files(
                        ts.clone(),
                        local_label.clone(),
                        format!("{} 个文件", paths.len()),
                        path_strs,
                        0,
                        *hash,
                    );
                }
            }

            if paused || role == DeviceRole::Stopped || !bulk_targets {
                let eng_emit = engine.clone();
                rt.spawn(async move {
                    eng_emit.emit_snapshot().await;
                });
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
                                if let Err(error) = tx
                                    .send(BulkSendJob::ClipboardImage {
                                        origin_device_id: local_id.clone(),
                                        content_hash: hash,
                                        width,
                                        height,
                                        png_bytes: png_bytes.clone(),
                                    })
                                    .await {
                                    tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                                }
                                continue;
                            }
                        }
                        if let Err(error) = ctx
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
                            .await {
                            tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                        }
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
                    {
                        let mut g = engine.inner.write();
                        g.pending_offers.insert(transfer_id.clone(), entries);
                        g.pending_offer_order.push_back(transfer_id.clone());
                        while g.pending_offer_order.len() > 16 {
                            if let Some(old_id) = g.pending_offer_order.pop_front() {
                                g.pending_offers.remove(&old_id);
                            }
                        }
                    }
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
                    if let Err(error) = tx.send(msg.clone()).await {
                        tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                    }
                }
                eng_emit.emit_snapshot().await;
            });
        });
    }

    fn record_transfer_progress(&self, progress: TransferProgress) {
        let is_terminal = !matches!(progress.status, TransferStatus::InProgress);
        let now = now_epoch_ms();
        let should_emit = if is_terminal {
            self.last_transfer_emit_ms.store(now, Ordering::Release);
            true
        } else {
            let prev = self.last_transfer_emit_ms.load(Ordering::Acquire);
            if now.saturating_sub(prev) >= 100 {
                self.last_transfer_emit_ms.store(now, Ordering::Release);
                true
            } else {
                false
            }
        };

        let mut drag_badge: Option<(String, u8, Option<String>, Option<DropTargetKind>)> = None;
        {
            let mut g = self.inner.write();
            if let Some(ref mut d) = g.outgoing_file_drag {
                if d.transfer_id == progress.transfer_id {
                    d.transferred_bytes = progress.transferred_bytes;
                    if should_emit {
                        let pct = if d.total_bytes > 0 {
                            ((d.transferred_bytes * 100) / d.total_bytes).min(100) as u8
                        } else {
                            50
                        };
                        drag_badge = Some((
                            format!(
                                "向 {} 拖入 {} 个文件 · {}",
                                d.target_device_name, d.file_count, d.summary
                            ),
                            pct,
                            d.target_label.clone(),
                            d.target_kind,
                        ));
                    }
                }
            }
            if let Some(ref mut d) = g.incoming_file_drag {
                if d.transfer_id == progress.transfer_id {
                    d.transferred_bytes = progress.transferred_bytes;
                }
            }
            let previous = g.transfers.get(&progress.transfer_id);
            audit::progress(previous, &progress);
            if !g.transfers.contains_key(&progress.transfer_id) {
                g.transfer_order.push_back(progress.transfer_id.clone());
            }
            g.transfers
                .insert(progress.transfer_id.clone(), progress.clone());
            // Keep transfer history strictly bounded (<= 24 items) to prevent unbounded RAM growth.
            while g.transfer_order.len() > 24 {
                if let Some(old_id) = g.transfer_order.pop_front() {
                    let active = g
                        .transfers
                        .get(&old_id)
                        .map(|t| matches!(t.status, TransferStatus::InProgress))
                        .unwrap_or(false);
                    if active {
                        g.transfer_order.push_back(old_id);
                        break;
                    }
                    g.transfers.remove(&old_id);
                }
            }
        }
        if let Some((summary, progress_pct, target_label, target_kind)) = drag_badge {
            self.emit_overlay(OverlayEffectEvent::DragBadge {
                visible: true,
                summary,
                progress_pct,
                target_label,
                target_kind,
            });
        }
        if should_emit {
            let _ = self
                .events_tx
                .send(EngineEvent::TransferProgress(progress));
        }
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

        self.push_log("files.sending",
            "info",
            format!("开始向 {peer_name} 发送 {total_files} 个文件"),
        );
        self.emit_snapshot().await;
        Ok(transfer_id)
    }

    pub async fn set_paused(self: &Arc<Self>, paused: bool) -> Result<(), String> {
        let _guard = self.session_gate.lock().await;
        let mut release_tx = None;
        let mut cancel_drag = None;
        let saved;
        let cap_screen = {
            let mut g = self.inner.write();
            let role = g.role;
            if role == DeviceRole::Stopped {
                return Ok(());
            }
            self.paused_atomic.store(paused, Ordering::Release);
            self.bump_hot_version();
            g.paused = paused;
            saved = self.save_session(&mut g.config, role, paused);
            if g.report_desktop().is_err() {
                tracing::warn!("未能更新无屏模式状态");
            }
            if paused {
                g.close_view();
                g.sender.stop();
                if let ActiveTarget::Remote { device_id, .. } = &g.active_target {
                    release_tx = g.peers.get(device_id).map(|p| p.control_tx.clone());
                }
                cancel_drag = g.outgoing_file_drag.take().map(|d| d.transfer_id);
                g.active_target = ActiveTarget::Local;
            }
            Self::sync_udp_focus_locked(&g);
            (g.capture_handle.clone(), g.local_screen.clone())
        };
        if paused {
            if let Some(injector) = self.client_injector.read().as_ref() {
                if injector.release_all().is_err() {
                    tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                }
            }
            if let Some(cap) = cap_screen.0 {
                cap.exit_remote_mode(
                    cap_screen.1.virtual_x + cap_screen.1.virtual_width / 2,
                    cap_screen.1.virtual_y + cap_screen.1.virtual_height / 2,
                );
            }
            session::notify_release(release_tx, cancel_drag).await;
            self.push_log("session.pause", "info", "已暂停键鼠与剪贴板共享");
        } else {
            self.push_log("session.resume", "info", "已恢复键鼠与剪贴板共享");
        }
        self.emit_snapshot().await;
        saved
    }

    pub async fn force_release_focus(self: &Arc<Self>) {
        self.release_focus(None).await;
    }

    async fn release_focus(self: &Arc<Self>, denied: Option<&mpsc::Sender<ControlMessage>>) {
        let (release_tx, cancel_drag, cap, screen) = {
            let mut g = self.inner.write();
            if let Some(source) = denied {
                let ActiveTarget::Remote { device_id, .. } = &g.active_target else { return };
                if !g.peers.get(device_id).is_some_and(|p| {
                    p.control_tx.same_channel(source) && p.inject_ready == Some(false)
                }) {
                    return;
                }
            }
            self.bump_hot_version();
            self.remote_left_down.store(false, Ordering::Release);
            self.carrying_pin_active.store(false, Ordering::Release);
            g.carrying_pin = None;
            let tx = match &g.active_target {
                ActiveTarget::Remote { device_id, .. } => {
                    g.peers.get(device_id).map(|p| p.control_tx.clone())
                }
                ActiveTarget::Local => None,
            };
            let drag = g.outgoing_file_drag.take().map(|d| d.transfer_id);
            g.close_view();
            g.active_target = ActiveTarget::Local;
            Self::sync_udp_focus_locked(&g);
            (tx, drag, g.capture_handle.clone(), g.local_screen.clone())
        };
        if let Some(cap) = cap {
            cap.exit_remote_mode(
                screen.virtual_x + screen.virtual_width / 2,
                screen.virtual_y + screen.virtual_height / 2,
            );
        }
        session::notify_release(release_tx, cancel_drag).await;
        if denied.is_some() {
            self.push_log("focus.recovered", "warn", "对端辅助功能权限已失效，焦点已返回本机");
        } else {
            self.push_log("focus.local", "info", "已手动将焦点释放回本机");
        }
        self.broadcast_topology_sync();
        self.emit_snapshot().await;
    }

    pub async fn set_peer_position(
        self: &Arc<Self>,
        device_id: String,
        pos: GridPos,
    ) -> Result<(), String> {
        tracing::info!(target: "crosslink_audit", event = "topology.request", peer = audit::id(&device_id), x = pos.x, y = pos.y);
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
            let _ = g.config.save_to(&self.config_file);
        }
        self.bump_hot_version();
        self.sync_connected_edges();
        self.broadcast_topology_sync();
        self.push_log("topology.moved", "info", format!("已调整屏幕拓扑位置至 ({}, {})", pos.x, pos.y));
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
        self.remove_peer_and_recover_focus(&device_id, &name, None).await;
    }

    pub async fn update_config(self: &Arc<Self>, mut new_cfg: AppConfig) -> Result<(), String> {
        {
            let mut g = self.inner.write();
            if new_cfg.port == 0 {
                return Err("主控监听端口无效".into());
            }
            // Settings forms can outlive a role switch, Stop, or a new pairing.
            new_cfg.device_id = g.config.device_id.clone();
            new_cfg.preferred_role = g.config.preferred_role;
            new_cfg.session_paused = g.config.session_paused;
            new_cfg.last_host_addr = g.config.last_host_addr.clone();
            new_cfg.pin = g.config.pin.clone();
            new_cfg.remembered_peers = g.config.remembered_peers.clone();
            new_cfg.swap_ctrl_meta_for_macos =
                matches!(new_cfg.cross_os_key_mode, CrossOsKeyMode::SwapCtrlMeta);
            new_cfg.peer_positions = g.config.peer_positions.clone();
            new_cfg.peer_profiles = g.config.peer_profiles.clone();
            new_cfg.desktop_auto_allow_hosts = g.config.desktop_auto_allow_hosts.clone();
            new_cfg
                .save_to(&self.config_file)
                .map_err(|e| format!("保存配置失败: {e}"))?;
            audit::settings(&g.config, &new_cfg);
            g.config = new_cfg.clone();
        }
        self.bump_hot_version();
        let snip_spec = parse_hotkey_string(&new_cfg.snip_hotkey);
        if let Some(cap) = self.inner.read().capture_handle.clone() {
            cap.set_snip_hotkey(snip_spec);
        }
        if let Some(w) = self.standalone_hotkey.read().as_ref() {
            w.set_hotkey(snip_spec);
        }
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
            let _ = g.config.save_to(&self.config_file);
        }
        self.push_log("pairing.pin_changed", "info", "已重新生成 6 位配对 PIN 码");
        self.emit_snapshot().await;
        pin
    }

    // =========================================================================
    // v0.2.0 Breakthrough Features API
    // =========================================================================

    /// Update cursor speed, scroll direction, and side-button gestures for one device.
    pub async fn update_peer_profile(
        self: &Arc<Self>,
        device_id: String,
        mut profile: PeerProfile,
    ) -> Result<(), String> {
        if device_id.trim().is_empty() || !profile.sensitivity.is_finite() || profile.sensitivity <= 0.0 {
            return Err("设备或灵敏度无效".into());
        }
        profile.sensitivity = profile.sensitivity.clamp(0.25, 3.5);
        {
            let mut g = self.inner.write();
            tracing::info!(target: "crosslink_audit", event = "profile.update", peer = audit::id(&device_id),
                sensitivity = profile.sensitivity,
                invert_x = profile.invert_scroll_x, invert_y = profile.invert_scroll_y, spaces = profile.side_buttons_as_spaces);
            let peer = g.peers.get(&device_id).ok_or("设备已断开")?;
            if profile.display_mode == DisplayMode::Headless && peer.identity.os != OsKind::Windows {
                return Err("无屏模式仅适用于 Windows 工作机".into());
            }
            let changed = g.headless(&device_id) != (profile.display_mode == DisplayMode::Headless);
            if changed && matches!(&g.active_target, ActiveTarget::Remote {device_id: id, ..} if *id == device_id) {
                return Err("请先返回主控再更改显示模式".into());
            }
            let mut next = g.config.clone();
            next.peer_profiles.insert(device_id.clone(), profile);
            next.save_to(&self.config_file).map_err(|e| format!("保存设备配置失败: {e}"))?;
            g.config = next;
            if changed && g.viewer.as_ref().is_some_and(|v| v.peer == device_id) {
                g.close_view();
            }
        }
        self.bump_hot_version();
        self.emit_snapshot().await;
        Ok(())
    }

    /// Sync Lock: lock all connected LAN peers first, then immediately lock this computer.
    pub async fn sync_lock_all(self: &Arc<Self>) -> Result<(), String> {
        let senders: Vec<mpsc::Sender<ControlMessage>> = {
            let g = self.inner.read();
            match g.role {
                DeviceRole::Host => g.peers.values().map(|p| p.control_tx.clone()).collect(),
                DeviceRole::Client => g.client_control_tx.iter().cloned().collect(),
                DeviceRole::Stopped => Vec::new(),
            }
        };
        let mut count = 0usize;
        for tx in senders {
            if let Err(error) = tx.send(ControlMessage::LockScreen).await {
                tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
            } else {
                count += 1;
            }
        }
        tracing::info!(target: "crosslink_audit", event = "lock.queued", count);
        self.push_log("lock.broadcast",
            "info",
            format!("已向 {count} 台联机设备广播联动锁屏指令，即将锁定本机"),
        );
        self.emit_snapshot().await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        lock_workstation().map_err(|e| format!("锁定本机失败: {e}"))
    }

    /// Send a standard 102-byte Wake-on-LAN UDP magic packet to wake an offline LAN computer.
    pub async fn wake_device(
        self: &Arc<Self>,
        mac_address: String,
        ip: Option<String>,
    ) -> Result<(), String> {
        send_wol_magic_packet(&mac_address, ip.as_deref())
            .map_err(|e| format!("唤醒失败: {e}"))?;
        self.push_log("wol.sent",
            "info",
            format!("已发送 Wake-on-LAN 魔术包唤醒设备 ({mac_address})"),
        );
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn forget_remembered_peer(self: &Arc<Self>, device_id: String) -> Result<(), String> {
        {
            let mut g = self.inner.write();
            g.config
                .remembered_peers
                .retain(|p| p.device_id != device_id);
            let _ = g.config.save_to(&self.config_file);
        }
        self.emit_snapshot().await;
        Ok(())
    }

    /// Cross-OS Handoff: capture active browser URL (or fallback to latest text/URL in Vault)
    /// and beam it directly to the remote peer to open instantaneously.
    pub async fn trigger_handoff(
        self: &Arc<Self>,
        target_device_id: Option<String>,
    ) -> Result<String, String> {
        let (target_tx, target_name, local_name, fallback_text) = {
            let g = self.inner.read();
            let fallback = g.vault.latest_text();
            match g.role {
                DeviceRole::Host => {
                    let peer = if let Some(ref id) = target_device_id {
                        g.peers.get(id)
                    } else if let ActiveTarget::Remote { ref device_id, .. } = g.active_target {
                        g.peers.get(device_id)
                    } else {
                        g.peers.values().next()
                    }
                    .ok_or_else(|| "当前没有已连接的设备可接收 Handoff".to_string())?;
                    (
                        peer.control_tx.clone(),
                        peer.identity.device_name.clone(),
                        g.config.device_name.clone(),
                        fallback,
                    )
                }
                DeviceRole::Client => {
                    let tx = g
                        .client_control_tx
                        .clone()
                        .ok_or_else(|| "尚未连接到主控端".to_string())?;
                    let name = g
                        .client_connected_host
                        .clone()
                        .unwrap_or_else(|| "主控端".to_string());
                    (tx, name, g.config.device_name.clone(), fallback)
                }
                DeviceRole::Stopped => return Err("请先启动主控或被控模式".to_string()),
            }
        };

        let captured = tokio::time::timeout(
            Duration::from_millis(2500),
            tokio::task::spawn_blocking(capture_active_browser_url),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .flatten();

        let (kind, content) = if let Some(c) = captured {
            c
        } else if let Some(txt) = fallback_text {
            let trimmed = txt.trim().to_string();
            if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                (HandoffKind::Url, trimmed)
            } else if !trimmed.is_empty() {
                (HandoffKind::Text, trimmed)
            } else {
                return Err("未检测到前台浏览器网址，且剪贴板时光机中暂无可发送内容".to_string());
            }
        } else {
            return Err("未检测到前台浏览器网址，请聚焦浏览器或先复制文本/链接后再试".to_string());
        };

        let preview: String = content.chars().take(72).collect();
        let content_bytes = content.len();
        target_tx
            .send(ControlMessage::HandoffOpen {
                kind,
                content,
                from_device: local_name,
            })
            .await
            .map_err(|_| "发送 Handoff 失败".to_string())?;

        let msg = format!("已将当前上下文瞬移至 {target_name}（{content_bytes} 字节）");
        self.push_log("handoff.sent", "info", &msg);
        self.emit_snapshot().await;
        Ok(format!("已将当前上下文瞬移至 {target_name}: {preview}"))
    }

    async fn handle_incoming_handoff(
        self: &Arc<Self>,
        kind: HandoffKind,
        content: String,
        from_device: String,
    ) {
        let preview: String = content.chars().take(80).collect();
        match kind {
            HandoffKind::Url => {
                let url_clone = content.clone();
                let res = tokio::task::spawn_blocking(move || {
                    open_url_in_default_browser(&url_clone)
                })
                .await;
                match res {
                    Ok(Ok(())) => {
                        self.push_log("handoff.opened",
                            "info",
                            format!("Handoff：已从 {from_device} 接力打开网页"),
                        );
                        self.emit_overlay(OverlayEffectEvent::HandoffToast {
                            from_device,
                            kind: "url".into(),
                            preview,
                        });
                    }
                    _ => {
                        self.push_log("handoff.open_failed", "warn", "Handoff 打开网页失败");
                    }
                }
            }
            HandoffKind::Text => {
                let hash = crosslink_clipboard::sha256_bytes(content.as_bytes());
                let written = self.clipboard.write_remote_text(&content, hash);
                self.inner.write().vault.record_text(
                    now_hms(),
                    format!("{from_device} (Handoff)"),
                    content,
                    hash,
                );
                match written {
                    Ok(()) => self.push_log("handoff.text", "info", format!("Handoff：已接收来自 {from_device} 的文本并写入剪贴板")),
                    Err(error) => self.push_log("handoff.write_failed", "warn", format!("Handoff 写入剪贴板失败: {error}")),
                }
                self.emit_overlay(OverlayEffectEvent::HandoffToast {
                    from_device,
                    kind: "text".into(),
                    preview,
                });
            }
        }
        self.emit_snapshot().await;
    }

    /// Pulse a visual Cursor Sonar radar ring on whichever screen currently holds the cursor.
    pub async fn trigger_cursor_sonar(self: &Arc<Self>) {
        let remote_target = {
            let g = self.inner.read();
            match &g.active_target {
                ActiveTarget::Remote {
                    device_id,
                    screen,
                    cursor_x,
                    cursor_y,
                    ..
                } => g.peers.get(device_id).map(|p| {
                    let nx = ((*cursor_x - screen.virtual_x) as f32
                        / screen.virtual_width.max(1) as f32)
                        .clamp(0.02, 0.98);
                    let ny = ((*cursor_y - screen.virtual_y) as f32
                        / screen.virtual_height.max(1) as f32)
                        .clamp(0.02, 0.98);
                    (p.control_tx.clone(), nx, ny)
                }),
                ActiveTarget::Local => None,
            }
        };

        if let Some((tx, nx, ny)) = remote_target {
            if let Err(error) = tx
                .send(ControlMessage::SonarPing {
                    norm_x: nx,
                    norm_y: ny,
                })
                .await {
                tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
            }
        } else {
            let (cx, cy) = get_cursor_position();
            let (screen, label) = {
                let g = self.inner.read();
                (g.local_screen.clone(), g.config.device_name.clone())
            };
            let nx = ((cx - screen.virtual_x) as f32 / screen.virtual_width.max(1) as f32)
                .clamp(0.02, 0.98);
            let ny = ((cy - screen.virtual_y) as f32 / screen.virtual_height.max(1) as f32)
                .clamp(0.02, 0.98);
            self.emit_overlay(OverlayEffectEvent::CursorSonar {
                norm_x: nx,
                norm_y: ny,
                label,
            });
        }
    }

    /// Unified Clipboard Vault: write a historical item back to local clipboard (and optionally
    /// trigger native Ctrl+V / Cmd+V after popup dismissal).
    pub async fn paste_vault_item(
        self: &Arc<Self>,
        item_id: String,
        auto_paste: bool,
    ) -> Result<(), String> {
        let item = self
            .inner
            .read()
            .vault
            .get(&item_id)
            .cloned()
            .ok_or_else(|| "剪贴板条目不存在".to_string())?;

        tracing::info!(target: "crosslink_audit", event = "vault.paste", kind = ?item.kind, auto_paste);
        match item.kind {
            ClipboardEntryKind::Text => {
                if let Some(ref text) = item.full_text {
                    let hash = crosslink_clipboard::sha256_bytes(text.as_bytes());
                    self.clipboard
                        .write_remote_text(text, hash)
                        .map_err(|e| format!("写入剪贴板失败: {e}"))?;
                    // Broadcast to connected peers too so cross-machine clipboard stays in sync.
                    self.broadcast_vault_text(text.clone(), hash).await;
                }
            }
            ClipboardEntryKind::Image => {
                if let Some(ref png) = item.image_png_bytes {
                    let hash = crosslink_clipboard::sha256_bytes(png);
                    self.clipboard
                        .write_remote_image_png(png, hash)
                        .map_err(|e| format!("写入图片剪贴板失败: {e}"))?;
                } else {
                    return Err("历史图片仅保留缩略图预览，原始像素已释放".to_string());
                }
            }
            ClipboardEntryKind::Files => {
                let existing: Vec<PathBuf> = item
                    .file_paths
                    .iter()
                    .map(PathBuf::from)
                    .filter(|p| p.exists())
                    .collect();
                if existing.is_empty() {
                    return Err("历史文件在本地已不存在".to_string());
                }
                self.clipboard
                    .write_remote_files(&existing)
                    .map_err(|e| format!("写入文件剪贴板失败: {e}"))?;
            }
        }

        if auto_paste {
            let inj = self
                .host_injector
                .read()
                .clone()
                .or_else(|| self.client_injector.read().clone())
                .or_else(|| create_injector().ok().map(Arc::new));
            if let Some(inj) = inj {
                tokio::task::spawn_blocking(move || {
                    std::thread::sleep(Duration::from_millis(90));
                    let mod_key = if OsKind::current() == OsKind::MacOS {
                        KeyCode::MetaLeft
                    } else {
                        KeyCode::ControlLeft
                    };
                    if inj.inject(
                        InputEvent::Key {
                            code: mod_key,
                            pressed: true,
                        },
                        false,
                    ).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                    if inj.inject(
                        InputEvent::Key {
                            code: KeyCode::KeyV,
                            pressed: true,
                        },
                        false,
                    ).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                    if inj.inject(
                        InputEvent::Key {
                            code: KeyCode::KeyV,
                            pressed: false,
                        },
                        false,
                    ).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                    if inj.inject(
                        InputEvent::Key {
                            code: mod_key,
                            pressed: false,
                        },
                        false,
                    ).is_err() {
                        tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
                    }
                });
            }
        }

        Ok(())
    }

    async fn broadcast_vault_text(&self, text: String, hash: [u8; 32]) {
        let (local_id, senders) = {
            let g = self.inner.read();
            let list: Vec<mpsc::Sender<ControlMessage>> = match g.role {
                DeviceRole::Host => g.peers.values().map(|p| p.control_tx.clone()).collect(),
                DeviceRole::Client => g.client_control_tx.iter().cloned().collect(),
                DeviceRole::Stopped => Vec::new(),
            };
            (g.config.device_id.clone(), list)
        };
        let seq = self.clipboard_seq.fetch_add(1, Ordering::Relaxed);
        let msg = ControlMessage::ClipboardSync {
            seq,
            origin_device_id: local_id,
            content_hash: hash,
            payload: ClipboardPayload::Text(text),
        };
        for tx in senders {
            if let Err(error) = tx.send(msg.clone()).await {
                tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
            }
        }
    }

    pub async fn toggle_vault_pin(self: &Arc<Self>, item_id: String) {
        let changed = self.inner.write().vault.toggle_pin(&item_id);
        tracing::info!(target: "crosslink_audit", event = "vault.toggle_pin", changed);
        self.emit_snapshot().await;
    }

    pub async fn delete_vault_item(self: &Arc<Self>, item_id: String) {
        let changed = self.inner.write().vault.delete(&item_id);
        tracing::info!(target: "crosslink_audit", event = "vault.delete", changed);
        self.emit_snapshot().await;
    }

    pub async fn clear_vault_unpinned(self: &Arc<Self>) {
        self.inner.write().vault.clear_unpinned();
        self.emit_snapshot().await;
    }

    /// Start or stop picture-in-picture streaming from a single peer.
    pub async fn set_peer_pip(
        self: &Arc<Self>,
        device_id: String,
        enabled: bool,
    ) -> Result<(), String> {
        let tx = {
            let mut g = self.inner.write();
            let peer = g
                .peers
                .get_mut(&device_id)
                .ok_or_else(|| "未找到目标设备".to_string())?;
            peer.screen_streaming = enabled;
            peer.control_tx.clone()
        };
        tx.send(ControlMessage::ScreenStreamControl {
            enabled,
            quality: StreamQuality::PipLive,
            monitor_index: Some(0),
        })
        .await
        .map_err(|_| "发送画面预览控制指令失败".to_string())?;
        self.emit_snapshot().await;
        Ok(())
    }

    /// Start Cross-OS Sidecar extended display mode: streams a virtual (macOS native CGVirtualDisplay)
    /// or secondary/selected Host monitor to the target Client at HD framerate.
    pub async fn start_sidecar(
        self: &Arc<Self>,
        peer_id: String,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<String, String> {
        self.stop_sidecar().await;

        let (ctrl_tx, bulk_tx, peer_name, local_id) = {
            let g = self.inner.read();
            let peer = g
                .peers
                .get(&peer_id)
                .ok_or_else(|| "未找到目标已连接设备".to_string())?;
            let btx = peer
                .bulk_tx
                .clone()
                .ok_or_else(|| "目标设备高速传输通道尚未就绪".to_string())?;
            (
                peer.control_tx.clone(),
                btx,
                peer.identity.device_name.clone(),
                g.config.device_id.clone(),
            )
        };

        let vd = tokio::task::spawn_blocking(move || open_sidecar_display(width, height, fps))
            .await
            .map_err(|e| format!("Sidecar 初始化任务异常: {e}"))?;

        let (monitor_idx, actual_w, actual_h, is_virtual) = match vd {
            Ok(handle) => {
                let info = (
                    handle.display_index,
                    handle.width,
                    handle.height,
                    handle.is_virtual,
                );
                *self.virtual_display.write() = Some(handle);
                info
            }
            Err(_) => {
                let s = get_screen_info();
                (
                    0,
                    s.virtual_width.max(1) as u32,
                    s.virtual_height.max(1) as u32,
                    false,
                )
            }
        };

        let bulk_gate = bulk_tx.clone();
        let streamer = ScreenStreamer::start_gated(
            monitor_idx,
            StreamQuality::SidecarHd,
            move || bulk_gate.capacity() >= 28,
            move |frame| {
                if bulk_tx.try_send(BulkSendJob::ScreenFrame {
                    device_id: local_id.clone(),
                    monitor_index: frame.monitor_index,
                    width: frame.width,
                    height: frame.height,
                    quality: StreamQuality::SidecarHd,
                    jpeg_bytes: frame.jpeg_bytes,
                }).is_err() {
                    tracing::trace!(target: "crosslink_count", frame_dropped = 1u64);
                }
            },
        );
        *self.sidecar_streamer.write() = Some(streamer);

        {
            let mut g = self.inner.write();
            g.sidecar_active_peer_id = Some(peer_id);
            g.sidecar_is_virtual = is_virtual;
            g.local_screen = get_screen_info();
        }

        let _ = ctrl_tx
            .send(ControlMessage::SidecarControl {
                enabled: true,
                width: actual_w,
                height: actual_h,
                fps,
            })
            .await;

        let msg = if is_virtual {
            format!("已开启 Cross-OS Sidecar 虚拟扩展屏 → {peer_name}（显示器 #{monitor_idx}, {actual_w}×{actual_h}）")
        } else {
            format!("已开启 Cross-OS Sidecar 借屏串流 → {peer_name}（主屏镜像 {actual_w}×{actual_h}；如需独立扩展屏请在系统接入副屏或虚拟显示器）")
        };
        self.push_log("sidecar.started", "info", &msg);
        self.emit_snapshot().await;
        Ok(msg)
    }

    pub async fn stop_sidecar(self: &Arc<Self>) {
        if let Some(s) = self.sidecar_streamer.write().take() {
            s.stop();
        }
        *self.virtual_display.write() = None;

        let prev_tx = {
            let mut g = self.inner.write();
            g.sidecar_is_virtual = false;
            g.sidecar_active_peer_id
                .take()
                .and_then(|id| g.peers.get(&id).map(|p| p.control_tx.clone()))
        };
        if let Some(tx) = prev_tx {
            let _ = tx
                .send(ControlMessage::SidecarControl {
                    enabled: false,
                    width: 0,
                    height: 0,
                    fps: 0,
                })
                .await;
            self.push_log("sidecar.stopped", "info", "已关闭 Cross-OS Sidecar 借屏扩展模式");
        }
        self.emit_snapshot().await;
    }

    /// Client-side helper: forward pointer/keyboard interactions inside the Sidecar window to Host.
    pub async fn send_sidecar_input(&self, monitor_index: u32, event: InputEvent) {
        if let Some(tx) = self.inner.read().client_control_tx.clone() {
            if tx
                .try_send(ControlMessage::SidecarInput {
                    monitor_index,
                    event,
                }).is_err() {
                tracing::trace!(target: "crosslink_count", queue_full = 1u64);
            }
        }
    }

    fn map_sidecar_input_to_monitor(&self, monitor_index: u32, event: InputEvent) -> InputEvent {
        match event {
            InputEvent::MouseMoveAbs { norm_x, norm_y } => {
                let s = get_screen_info();
                if let Some(mon) = s.monitors.get(monitor_index as usize) {
                    let px = mon.x as f32 + norm_x.clamp(0.0, 1.0) * mon.width.max(1) as f32;
                    let py = mon.y as f32 + norm_y.clamp(0.0, 1.0) * mon.height.max(1) as f32;
                    let gx = ((px - s.virtual_x as f32) / s.virtual_width.max(1) as f32)
                        .clamp(0.0, 1.0);
                    let gy = ((py - s.virtual_y as f32) / s.virtual_height.max(1) as f32)
                        .clamp(0.0, 1.0);
                    InputEvent::MouseMoveAbs {
                        norm_x: gx,
                        norm_y: gy,
                    }
                } else {
                    InputEvent::MouseMoveAbs { norm_x, norm_y }
                }
            }
            other => other,
        }
    }

    // =========================================================================
    // v0.3.0 Cross-Device Free Snip, Annotations & Floating Sticky Pin API
    // =========================================================================

    pub fn local_device_name(&self) -> String {
        self.inner.read().config.device_name.clone()
    }

    pub fn local_role(&self) -> DeviceRole {
        self.inner.read().role
    }

    pub fn receive_dir(&self) -> PathBuf {
        PathBuf::from(self.inner.read().config.receive_dir.clone())
    }

    /// Return connected neighbor `(device_id, device_name)` on each of `[Left, Right, Top, Bottom]`
    /// for the current machine (works symmetrically on Host and Client!).
    pub fn connected_neighbor_edges(&self) -> [Option<(String, String)>; 4] {
        let g = self.inner.read();
        let edges = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom];
        let mut out: [Option<(String, String)>; 4] = [None, None, None, None];
        match g.role {
            DeviceRole::Host => {
                for (i, edge) in edges.into_iter().enumerate() {
                    if let Some(n) = g.topology.neighbor_of(HOST_NODE_ID, edge) {
                        if let Some(peer) = g.peers.get(&n.device_id) {
                            out[i] = Some((
                                peer.identity.device_id.clone(),
                                peer.identity.device_name.clone(),
                            ));
                        }
                    }
                }
            }
            DeviceRole::Client => {
                let my_id = &g.config.device_id;
                if let Some(me) = g
                    .client_topology_devices
                    .iter()
                    .find(|d| &d.device_id == my_id)
                {
                    let (mx, my) = (me.grid_x, me.grid_y);
                    let deltas = [(-1, 0), (1, 0), (0, -1), (0, 1)];
                    for (i, (dx, dy)) in deltas.into_iter().enumerate() {
                        if let Some(nb) = g
                            .client_topology_devices
                            .iter()
                            .find(|d| d.grid_x == mx + dx && d.grid_y == my + dy)
                        {
                            out[i] = Some((nb.device_id.clone(), nb.device_name.clone()));
                        }
                    }
                }
            }
            DeviceRole::Stopped => {}
        }
        out
    }

    /// Trigger the free-region screenshot overlay (`#snip`) on whichever machine currently holds
    /// active cursor focus (Host locally, or remote focused Client via `ControlMessage::SnipStart`).
    pub async fn trigger_snip(self: &Arc<Self>) {
        let now = now_epoch_ms();
        let prev = self.last_snip_trigger_ms.load(Ordering::Acquire);
        if now.saturating_sub(prev) < 250 {
            tracing::debug!(target: "crosslink_audit", event = "snip.debounced");
            return;
        }
        self.last_snip_trigger_ms.store(now, Ordering::Release);

        let remote_tx = {
            let g = self.inner.read();
            if g.role == DeviceRole::Host && !g.paused {
                match &g.active_target {
                    ActiveTarget::Remote {
                        device_id,
                        device_name,
                        ..
                    } => g
                        .peers
                        .get(device_id)
                        .map(|p| (p.control_tx.clone(), device_name.clone())),
                    ActiveTarget::Local => None,
                }
            } else {
                None
            }
        };

        if let Some((tx, peer_name)) = remote_tx {
            if let Err(error) = tx.send(ControlMessage::SnipStart).await {
                tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                return;
            }
            self.push_log("snip.remote", "info", format!("已向对端 {peer_name} 发送截图请求"));
        } else {
            self.emit_ui_action(UiActionEvent::OpenSnip);
        }
    }

    fn complete_host_pin_carry_drop(&self) {
        let mut g = self.inner.write();
        if let Some((pid, pin_id)) = g.carrying_pin.take() {
            if let Some(peer) = g.peers.get(&pid) {
                if peer
                    .control_tx
                    .try_send(ControlMessage::PinCarryDrop { pin_id }).is_err() {
                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_host_received_pin(
        self: &Arc<Self>,
        sender_id: &str,
        sender_name: &str,
        pin_id: String,
        target_device_id: Option<String>,
        origin_device_name: String,
        logical_width: u32,
        logical_height: u32,
        scale: f32,
        opacity: f32,
        entry_edge: Option<Edge>,
        normalized_pos: f32,
        carry_mode: bool,
        png_bytes: Vec<u8>,
    ) {
        // 1. Check if this Pin is addressed to ANOTHER connected Client (multi-machine relay: Client A -> Host -> Client B).
        let relay_target = {
            let g = self.inner.read();
            target_device_id.as_deref().and_then(|tid| {
                if tid != g.config.device_id && tid != HOST_NODE_ID && tid != sender_id {
                    g.peers.get(tid).and_then(|p| {
                        p.bulk_tx.clone().map(|btx| {
                            (
                                tid.to_string(),
                                p.identity.device_name.clone(),
                                p.identity.os,
                                p.screen.clone(),
                                p.control_tx.clone(),
                                btx,
                                p.inject_ready == Some(true) && !g.headless(tid),
                            )
                        })
                    })
                } else {
                    None
                }
            })
        };

        if let Some((
            tid,
            tname,
            tos,
            tscreen,
            tctrl_tx,
            tbulk_tx,
            tinject_ready,
        )) = relay_target
        {
            if carry_mode && tinject_ready {
                let edge_in = entry_edge.unwrap_or(Edge::Left);
                let (cx, cy) = edge_entry_coords(&tscreen, edge_in, normalized_pos);
                let leave_tx = {
                    let mut g = self.inner.write();
                    let prev_tx = g.peers.get(sender_id).map(|p| p.control_tx.clone());
                    g.close_view();
                    g.active_target = ActiveTarget::Remote {
                        device_id: tid.clone(),
                        device_name: tname.clone(),
                        os: tos,
                        screen: tscreen,
                        cursor_x: cx,
                        cursor_y: cy,
                    };
                    g.carrying_pin = Some((tid.clone(), pin_id.clone()));
                    Self::sync_udp_focus_locked(&g);
                    prev_tx
                };
                self.carrying_pin_active.store(true, Ordering::Release);
                self.bump_hot_version();
                if let Some(ltx) = leave_tx {
                    if ltx.try_send(ControlMessage::Leave).is_err() {
                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                    }
                }
                if tctrl_tx.try_send(ControlMessage::Enter {
                    edge: edge_in,
                    normalized_pos,
                }).is_err() {
                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                }
                self.broadcast_topology_sync();
            }

            let _ = tbulk_tx
                .send(BulkSendJob::PinImage {
                    pin_id: pin_id.clone(),
                    target_device_id: None,
                    origin_device_name: origin_device_name.clone(),
                    logical_width,
                    logical_height,
                    scale,
                    opacity,
                    entry_edge,
                    normalized_pos,
                    carry_mode,
                    png_bytes,
                })
                .await;
            if carry_mode && !is_left_button_down() && self.carrying_pin_active.swap(false, Ordering::AcqRel) {
                self.complete_host_pin_carry_drop();
            }
            self.push_log("pin.relay",
                "info",
                format!("已中继来自 {sender_name} 的跨屏贴图至 {tname}"),
            );
            self.emit_snapshot().await;
            return;
        }

        // 2. Otherwise, the Pin is landing on Host!
        // If `carry_mode` is true and Host's mouse is currently controlling the sender Client,
        // seamlessly pull cursor focus back to Host at the exact opposite edge coordinates!
        if carry_mode {
            let return_info = {
                let mut g = self.inner.write();
                if matches!(&g.active_target, ActiveTarget::Remote { device_id, .. } if device_id == sender_id)
                {
                    let leave_tx = g.peers.get(sender_id).map(|p| p.control_tx.clone());
                    let edge_in = entry_edge.unwrap_or(Edge::Right);
                    let (rx, ry) = reentry_coords(&g.local_screen, edge_in, normalized_pos);
                    let local_name = g.config.device_name.clone();
                    g.close_view();
                    g.active_target = ActiveTarget::Local;
                    g.carrying_pin = None;
                    Self::sync_udp_focus_locked(&g);
                    Some((leave_tx, g.capture_handle.clone(), rx, ry, edge_in, local_name))
                } else {
                    None
                }
            };
            if let Some((leave_tx, cap_opt, rx, ry, edge_in, local_name)) = return_info {
                self.carrying_pin_active.store(false, Ordering::Release);
                self.remote_left_down.store(false, Ordering::Release);
                self.last_switch_ms.store(now_epoch_ms(), Ordering::Relaxed);
                self.bump_hot_version();
                if let Some(ltx) = leave_tx {
                    if ltx.try_send(ControlMessage::Leave).is_err() {
                        tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                    }
                }
                if let Some(cap) = cap_opt {
                    cap.exit_remote_mode(rx, ry);
                }
                self.emit_overlay(OverlayEffectEvent::EdgePortal {
                    edge: edge_in,
                    normalized_pos,
                    target_name: local_name,
                    incoming: true,
                });
                self.broadcast_topology_sync();
                self.emit_snapshot().await;
            }
        }

        self.push_log("pin.received",
            "info",
            format!("收到来自 {origin_device_name} 的跨屏贴图（{logical_width}×{logical_height}）"),
        );
        self.emit_ui_action(UiActionEvent::OpenPin {
            pin_id,
            origin_device_name,
            logical_width,
            logical_height,
            scale,
            opacity,
            entry_edge,
            normalized_pos,
            carry_mode,
            png_bytes,
        });
    }

    /// 1-click "Pin to Peer": send a floating sticky Pin image directly onto a target peer's screen
    /// (works Host -> Client, Client -> Host, and Client A -> Client B via Host relay).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_pin_to_peer(
        self: &Arc<Self>,
        target_device_id: Option<String>,
        pin_id: String,
        logical_width: u32,
        logical_height: u32,
        scale: f32,
        opacity: f32,
        png_bytes: Vec<u8>,
    ) -> Result<String, String> {
        let (bulk_tx, forward_target, target_name, local_name) = {
            let g = self.inner.read();
            let local_name = g.config.device_name.clone();
            match g.role {
                DeviceRole::Host => {
                    let peer = if let Some(ref id) = target_device_id {
                        g.peers.get(id)
                    } else if let ActiveTarget::Remote { ref device_id, .. } = g.active_target {
                        g.peers.get(device_id)
                    } else {
                        g.peers.values().next()
                    }
                    .ok_or_else(|| "当前没有已连接的对端设备".to_string())?;
                    let btx = peer
                        .bulk_tx
                        .clone()
                        .ok_or_else(|| "对端高速传输通道尚未就绪".to_string())?;
                    (btx, None, peer.identity.device_name.clone(), local_name)
                }
                DeviceRole::Client => {
                    let btx = g
                        .client_bulk_tx
                        .clone()
                        .ok_or_else(|| "尚未连接到主控端高速传输通道".to_string())?;
                    let target_name = target_device_id
                        .as_deref()
                        .and_then(|tid| {
                            g.client_topology_devices
                                .iter()
                                .find(|d| d.device_id == tid)
                                .map(|d| d.device_name.clone())
                        })
                        .or_else(|| g.client_connected_host.clone())
                        .unwrap_or_else(|| "主控端".to_string());
                    (btx, target_device_id, target_name, local_name)
                }
                DeviceRole::Stopped => return Err("请先启动主控或被控模式并连接设备".to_string()),
            }
        };

        bulk_tx
            .send(BulkSendJob::PinImage {
                pin_id,
                target_device_id: forward_target,
                origin_device_name: local_name,
                logical_width,
                logical_height,
                scale,
                opacity,
                entry_edge: None,
                normalized_pos: 0.5,
                carry_mode: false,
                png_bytes,
            })
            .await
            .map_err(|_| "发送贴图失败：传输通道已关闭".to_string())?;

        self.push_log("pin.sent", "info", format!("已将贴图瞬移至 {target_name}"));
        self.emit_snapshot().await;
        Ok(target_name)
    }

    /// Drag-to-edge seamless Pin handoff: transmits the Pin to the neighbor across `edge`,
    /// switches cursor focus across the edge in lockstep, and spawns the Pin in live carry mode.
    #[allow(clippy::too_many_arguments)]
    pub async fn handoff_pin_across_edge(
        self: &Arc<Self>,
        pin_id: String,
        edge: Edge,
        normalized_pos: f32,
        logical_width: u32,
        logical_height: u32,
        scale: f32,
        opacity: f32,
        png_bytes: Vec<u8>,
    ) -> Result<String, String> {
        let role = self.inner.read().role;
        match role {
            DeviceRole::Host => {
                let setup = {
                    let mut g = self.inner.write();
                    let Some(neighbor) = g.topology.neighbor_of(HOST_NODE_ID, edge) else {
                        return Err("该屏幕边缘没有连接相邻设备".to_string());
                    };
                    let target_id = neighbor.device_id.clone();
                    let Some(peer) = g.peers.get(&target_id) else {
                        return Err("目标设备未连接".to_string());
                    };
                    if g.headless(&target_id) {
                        return Err("无屏模式下请先切入工作机再传送贴图".into());
                    }
                    if peer.inject_ready != Some(true) {
                        return Err(format!(
                            "无法拖入 {}：对方尚未授予系统辅助功能权限",
                            peer.identity.device_name
                        ));
                    }
                    let Some(btx) = peer.bulk_tx.clone() else {
                        return Err(format!(
                            "{} 的传输通道尚未就绪",
                            peer.identity.device_name
                        ));
                    };
                    let peer_name = peer.identity.device_name.clone();
                    let peer_os = peer.identity.os;
                    let peer_screen = peer.screen.clone();
                    let ctrl_tx = peer.control_tx.clone();
                    let host_screen = g.local_screen.clone();
                    let local_name = g.config.device_name.clone();
                    let cap_opt = g.capture_handle.clone();
                    let (cx, cy) =
                        edge_entry_coords(&peer_screen, edge.opposite(), normalized_pos);

                    g.close_view();
                    g.active_target = ActiveTarget::Remote {
                        device_id: target_id.clone(),
                        device_name: peer_name.clone(),
                        os: peer_os,
                        screen: peer_screen,
                        cursor_x: cx,
                        cursor_y: cy,
                    };
                    g.carrying_pin = Some((target_id, pin_id.clone()));
                    Self::sync_udp_focus_locked(&g);
                    (
                        peer_name,
                        local_name,
                        ctrl_tx,
                        btx,
                        host_screen,
                        cap_opt,
                    )
                };

                let (peer_name, local_name, ctrl_tx, bulk_tx, host_screen, cap_opt) = setup;
                self.carrying_pin_active.store(true, Ordering::Release);
                self.remote_left_down.store(false, Ordering::Release);
                self.last_switch_ms.store(now_epoch_ms(), Ordering::Relaxed);
                self.bump_hot_version();

                // Enter remote cursor capture immediately and beam the Pin over BulkTransfer.
                let anchor_x = host_screen.virtual_x + host_screen.virtual_width / 2;
                let anchor_y = host_screen.virtual_y + host_screen.virtual_height / 2;
                if ctrl_tx.try_send(ControlMessage::Enter {
                    edge: edge.opposite(),
                    normalized_pos,
                }).is_err() {
                    tracing::trace!(target: "crosslink_count", queue_full = 1u64);
                }
                if let Some(cap) = cap_opt {
                    cap.enter_remote_mode(anchor_x, anchor_y);
                }

                // Race guard: if user already released physical LButton right as edge triggered,
                // mark carry_mode = false (or emit PinCarryDrop immediately) so it never gets stuck!
                let still_holding = is_left_button_down();
                if !still_holding {
                    self.carrying_pin_active.store(false, Ordering::Release);
                    self.inner.write().carrying_pin = None;
                }

                self.emit_overlay(OverlayEffectEvent::EdgePortal {
                    edge,
                    normalized_pos,
                    target_name: peer_name.clone(),
                    incoming: false,
                });

                bulk_tx
                    .send(BulkSendJob::PinImage {
                        pin_id: pin_id.clone(),
                        target_device_id: None,
                        origin_device_name: local_name,
                        logical_width,
                        logical_height,
                        scale,
                        opacity,
                        entry_edge: Some(edge.opposite()),
                        normalized_pos,
                        carry_mode: still_holding,
                        png_bytes,
                    })
                    .await
                    .map_err(|_| "跨屏拖入贴图失败：通道已断开".to_string())?;

                // Re-check after async send in case button was released during the ~2ms channel send
                if still_holding
                    && !is_left_button_down()
                    && self.carrying_pin_active.swap(false, Ordering::AcqRel)
                {
                    self.complete_host_pin_carry_drop();
                }

                self.push_log("pin.carry", "info", format!("已将悬浮贴图跨屏拖入 {peer_name}"));
                self.broadcast_topology_sync();
                self.emit_snapshot().await;
                Ok(peer_name)
            }
            DeviceRole::Client => {
                let edges = self.connected_neighbor_edges();
                let edge_idx = match edge {
                    Edge::Left => 0,
                    Edge::Right => 1,
                    Edge::Top => 2,
                    Edge::Bottom => 3,
                };
                let Some((target_id, target_name)) = edges[edge_idx].clone() else {
                    return Err("该屏幕边缘没有连接相邻设备".to_string());
                };
                let (bulk_tx, local_name) = {
                    let g = self.inner.read();
                    let btx = g
                        .client_bulk_tx
                        .clone()
                        .ok_or_else(|| "传输通道尚未就绪".to_string())?;
                    (btx, g.config.device_name.clone())
                };

                self.emit_overlay(OverlayEffectEvent::EdgePortal {
                    edge,
                    normalized_pos,
                    target_name: target_name.clone(),
                    incoming: false,
                });

                bulk_tx
                    .send(BulkSendJob::PinImage {
                        pin_id,
                        target_device_id: Some(target_id),
                        origin_device_name: local_name,
                        logical_width,
                        logical_height,
                        scale,
                        opacity,
                        entry_edge: Some(edge.opposite()),
                        normalized_pos,
                        carry_mode: true,
                        png_bytes,
                    })
                    .await
                    .map_err(|_| "跨屏拖出贴图失败：传输通道已关闭".to_string())?;

                self.push_log("pin.carry", "info", format!("已将悬浮贴图跨屏拖至 {target_name}"));
                self.emit_snapshot().await;
                Ok(target_name)
            }
            DeviceRole::Stopped => Err("未连接到任何设备".to_string()),
        }
    }

    /// Write a PNG image (e.g. from Snip or Pin) directly to local OS clipboard, record it into
    /// Clipboard Vault, and broadcast it to all connected peers!
    pub async fn write_png_to_clipboard(
        self: &Arc<Self>,
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let hash = crosslink_clipboard::sha256_bytes(&png_bytes);
        let cb_ref = self.clipboard.clone();
        let data_for_cb = png_bytes.clone();
        let (wr, thumb) = tokio::task::spawn_blocking(move || {
            let wr = cb_ref.write_remote_image_png(&data_for_cb, hash);
            let thumb = if wr.is_ok() {
                make_png_thumbnail_data_url(&data_for_cb)
            } else {
                None
            };
            (wr, thumb)
        })
        .await
        .map_err(|e| format!("剪贴板任务异常: {e}"))?;

        wr.map_err(|e| format!("写入剪贴板图片失败: {e}"))?;

        let (local_id, local_name, targets, disk_job) = {
            let mut g = self.inner.write();
            let ts = now_hms();
            let label = format!("{} (截图)", g.config.device_name);
            g.vault.record_image_with_thumb(
                ts.clone(),
                label.clone(),
                width,
                height,
                png_bytes.clone(),
                thumb,
                hash,
            );
            let disk = g.vault.prepare_disk_payload();
            if g.clipboard_history.len() >= 25 {
                g.clipboard_history.pop_back();
            }
            g.clipboard_history.push_front(ClipboardHistoryEntry {
                id: Uuid::new_v4().to_string(),
                timestamp: ts,
                source_device: label,
                kind: ClipboardEntryKind::Image,
                summary: format!("截图 {width}×{height}"),
                size_bytes: png_bytes.len() as u64,
                transfer_id: None,
            });
            let list: Vec<(Option<mpsc::Sender<BulkSendJob>>, mpsc::Sender<ControlMessage>)> =
                if g.paused || !g.config.clipboard_sync_image {
                    Vec::new()
                } else {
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
                    }
                };
            (g.config.device_id.clone(), g.config.device_name.clone(), list, disk)
        };

        if let Some((path, json)) = disk_job {
            tokio::task::spawn_blocking(move || {
                ClipboardVault::write_disk_payload(path, json);
            });
        }

        if !targets.is_empty() {
            let seq = self.clipboard_seq.fetch_add(1, Ordering::Relaxed);
            let offload = png_bytes.len() > CLIPBOARD_IMAGE_BULK_THRESHOLD;
            for (btx, ctx) in targets {
                if offload {
                    if let Some(tx) = btx {
                        if let Err(error) = tx
                            .send(BulkSendJob::ClipboardImage {
                                origin_device_id: local_id.clone(),
                                content_hash: hash,
                                width,
                                height,
                                png_bytes: png_bytes.clone(),
                            })
                            .await {
                            tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                        }
                        continue;
                    }
                }
                if let Err(error) = ctx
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
                    .await {
                    tracing::warn!(target: "crosslink_audit", event = "queue.closed", error = %error);
                }
            }
        }

        self.push_log("snip.copied",
            "info",
            format!("{local_name} 截图已复制到剪贴板（{width}×{height}）并同步至联机设备"),
        );
        self.emit_snapshot().await;
        Ok(())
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

fn copy_entry_to_dir(src: &Path, target_dir: &Path) -> std::io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing file name"))?;
    let target = deduplicate_desktop_path(&target_dir.join(name));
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
