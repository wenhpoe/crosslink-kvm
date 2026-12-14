//! Safe projections only. Never serialize a snapshot, command payload or error.
use crate::config::AppConfig;
pub use crosslink_net::transfer::audit_id as id;
use crosslink_protocol::{ControlMessage, InputEvent};

pub fn reason(raw: &str) -> &'static str {
    let text = raw.to_ascii_lowercase();
    let groups: &[(&str, &[&str])] = &[
        (
            "timeout",
            &["time out", "timeout", "timed out", "超时", "10060"],
        ),
        (
            "permission",
            &["permission", "denied", "拒绝访问", "权限", "os error 5)"],
        ),
        ("authentication", &["认证", "配对", "pin 码", "auth proof"]),
        ("refused", &["refused", "10061", "拒绝"]),
        ("reset", &["reset", "10054", "强迫关闭"]),
        ("address_in_use", &["address already", "10048", "占用"]),
        ("integrity", &["checksum", "校验"]),
        ("no_space", &["no space", "空间不足", "os error 112)"]),
        (
            "disconnected",
            &["未连接", "断开", "closed", "eof", "关闭", "broken pipe"],
        ),
        (
            "not_found",
            &["not found", "no such", "不存在", "找不到", "未找到"],
        ),
        (
            "protocol",
            &["protocol", "协议", "版本", "非 crosslink", "frame size"],
        ),
        ("invalid", &["invalid", "无效", "非法", "为空"]),
        ("crypto", &["crypto", "解密"]),
        ("cancelled", &["cancel", "取消"]),
        ("unavailable", &["不可用", "未就绪", "尚未", "不支持"]),
        ("io", &["i/o error", "os error", "写入", "读取"]),
    ];
    groups
        .iter()
        .find(|(_, words)| words.iter().any(|w| text.contains(w)))
        .map_or("other", |(key, _)| *key)
}

pub(crate) fn settings(old: &AppConfig, new: &AppConfig) {
    macro_rules! change {
        ($($field:ident),+) => {$(
            if old.$field != new.$field {
                tracing::info!(target:"crosslink_audit",event="config.changed",
                    setting=stringify!($field), before=?old.$field,after=?new.$field);
            }
        )+};
    }
    change!(
        port,
        preferred_role,
        edge_switch_delay_ms,
        corner_dead_zone_px,
        cross_os_key_mode,
        swap_ctrl_meta_for_macos,
        fullscreen_guard_enabled,
        edge_barrier_threshold_px,
        edge_modifier_gate,
        overlay_effects_enabled,
        clipboard_sync_text,
        clipboard_sync_image,
        clipboard_sync_files,
        auto_accept_clipboard_files,
        max_auto_file_mb,
        minimize_to_tray_on_close,
        auto_check_updates
    );
    for (setting, changed) in [
        ("theme", old.theme != new.theme),
        ("pin", old.pin != new.pin),
        ("snip_hotkey", old.snip_hotkey != new.snip_hotkey),
        ("receive_dir", old.receive_dir != new.receive_dir),
        ("device_name", old.device_name != new.device_name),
        ("last_host_addr", old.last_host_addr != new.last_host_addr),
    ] {
        if changed {
            tracing::info!(target:"crosslink_audit",event="config.changed",setting);
        }
    }
}

pub(crate) fn progress(
    previous: Option<&crosslink_net::transfer::TransferProgress>,
    now: &crosslink_net::transfer::TransferProgress,
) {
    use crosslink_net::transfer::TransferStatus;
    let bucket = |n: u64| {
        n.saturating_mul(10)
            .checked_div(now.total_bytes)
            .unwrap_or(0)
    };
    if matches!(now.status, TransferStatus::InProgress)
        && previous.is_some_and(|p| bucket(p.transferred_bytes) == bucket(now.transferred_bytes))
    {
        tracing::trace!(target:"crosslink_count",transfer_updates=1u64);
        return;
    }
    tracing::info!(target:"crosslink_audit",event="transfer.progress",transfer=id(&now.transfer_id),
        status=?now.status,direction=?now.direction,bytes=now.transferred_bytes,total=now.total_bytes,
        files=now.completed_files,total_files=now.total_files,reason=now.error.as_deref().map(reason));
}

pub(crate) fn control(msg: &ControlMessage, direction: &'static str, remote: &str) {
    use ControlMessage::*;
    let action = match msg {
        Ping { .. } | Pong { .. } | FileDragTargetUpdate { .. } => return,
        Input(event) => {
            if direction == "receive" {
                match event {
                    InputEvent::Key { .. } => {
                        tracing::trace!(target:"crosslink_count", keyboard=1u64)
                    }
                    InputEvent::ReleaseAll => {
                        tracing::info!(target:"crosslink_audit",event="input.release_all")
                    }
                    _ => tracing::trace!(target:"crosslink_count", mouse_tcp=1u64),
                }
            }
            return;
        }
        SidecarInput { .. } => return,
        EdgeDragProbe { .. } => return tracing::trace!(target:"crosslink_count",edge_probe=1u64),
        FileDragStart {
            transfer_id,
            files,
            total_bytes,
            edge,
            ..
        } => {
            return tracing::info!(target:"crosslink_audit",
            event="drag.start", peer=id(remote),phase=direction,transfer=id(transfer_id),files=files.len(),bytes=*total_bytes,edge=?edge)
        }
        FileDragDrop { transfer_id }
        | FileDragCancel { transfer_id }
        | RequestFileTransfer { transfer_id } => {
            let action = match msg {
                FileDragDrop { .. } => "drop",
                FileDragCancel { .. } => "cancel",
                _ => "request",
            };
            return tracing::info!(target:"crosslink_audit",event="drag.action",peer=id(remote),phase=direction,action,transfer=id(transfer_id));
        }
        FileDragResult {
            transfer_id,
            success,
            file_count,
            target_kind,
            ..
        } => {
            return tracing::info!(target:"crosslink_audit",
            event="drag.result",peer=id(remote),phase=direction,transfer=id(transfer_id),success=*success,files=*file_count,target_kind=?target_kind)
        }
        Enter { edge, .. } => {
            return tracing::info!(target:"crosslink_audit",event="focus.enter",peer=id(remote),phase=direction,edge=?edge)
        }
        Leave => "leave",
        Disconnect { .. } => "disconnect",
        ScreenUpdate(_) => "screen_update",
        TopologySync {
            devices,
            active_focus_device_id,
        } => {
            return tracing::debug!(target:"crosslink_audit",
            event="topology.sync",peer=id(remote),phase=direction,devices=devices.len(),focus=id(active_focus_device_id))
        }
        RequestMoveDevice {
            device_id,
            grid_x,
            grid_y,
        } => {
            return tracing::info!(target:"crosslink_audit",
            event="topology.move",peer=id(remote),phase=direction,device_ref=id(device_id),x=*grid_x,y=*grid_y)
        }
        ClipboardSync {
            seq,
            origin_device_id,
            ..
        } => {
            return tracing::debug!(target:"crosslink_audit",
            event="clipboard.sync",peer=id(remote),phase=direction,origin=id(origin_device_id),seq=*seq)
        }
        DesktopStream(_) | DesktopStreamMulti { .. } | DesktopStatus(_) => return,
        PeerInfo { .. } => "peer_info",
        LockScreen => "lock",
        Reserved17(_) => return,
        HandoffOpen { kind, content, .. } => {
            return tracing::info!(target:"crosslink_audit",
            event="handoff", peer=id(remote),phase=direction,kind=?kind,bytes=content.len())
        }
        ScreenStreamControl {
            enabled, quality, ..
        } => {
            return tracing::info!(target:"crosslink_audit",
            event="stream",peer=id(remote),phase=direction,enabled=*enabled,quality=?quality)
        }
        SidecarControl {
            enabled,
            width,
            height,
            fps,
        } => {
            return tracing::info!(target:"crosslink_audit",
            event="sidecar",peer=id(remote),phase=direction,enabled=*enabled,width=*width,height=*height,fps=*fps)
        }
        SonarPing { .. } => "sonar",
        PermissionStatus { .. } => "permissions",
        InputBlockedByUipi => "uipi_blocked",
        SnipStart => "snip",
        PinCarryDrop { pin_id } => {
            return tracing::info!(target:"crosslink_audit",event="pin.drop",peer=id(remote),phase=direction,pin_ref=id(pin_id))
        }
    };
    tracing::debug!(target:"crosslink_audit",event="control",peer=id(remote),phase=direction,action);
}
