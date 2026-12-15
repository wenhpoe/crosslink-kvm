use super::*;
use crosslink_capture::{
    CursorShapeSampler, DesktopCaptureConfig, DesktopCaptureOutcome, DesktopCapturer,
    DesktopFramePayload,
};
use crosslink_input::DesktopOutput;
use crosslink_net::crypto::{compute_auth_proof, verify_auth_proof};
use crosslink_net::HandshakedConnection;
use crosslink_protocol::{
    DesktopCursorShape, DesktopFeedback, DesktopFrame, DesktopPacket, DesktopStreamConfig,
};
use serde::Serialize;
use tokio::sync::Notify;
use tokio::time::timeout;

const IO_LIMIT: Duration = Duration::from_secs(3);
const CURSOR_ONLY_INTERVAL: Duration = Duration::from_millis(33);
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(500);
const MAX_IN_FLIGHT_PACKETS: u64 = 3;
const INITIAL_JPEG_QUALITY: u8 = 84;
const MIN_JPEG_QUALITY: u8 = 64;
const MAX_JPEG_QUALITY: u8 = 90;
pub(super) const MAX_HEADLESS_DISPLAYS: usize = 4;

/// Per-display mutual-auth domain tags on `ChannelKind::Desktop`.
/// Display 0 keeps the exact v1..v4 tags (`desktop-sender` / `desktop-receiver`) for 100%
/// backwards compatibility; extended displays `1..3` bind their display index into the HMAC proof.
pub(super) fn desktop_auth_tags(display_index: usize) -> (Vec<u8>, Vec<u8>) {
    if display_index == 0 {
        (b"desktop-sender".to_vec(), b"desktop-receiver".to_vec())
    } else {
        (
            format!("desktop-sender-{display_index}").into_bytes(),
            format!("desktop-receiver-{display_index}").into_bytes(),
        )
    }
}

/// Wire-identical borrowed view of `DesktopFrame` (v1) so resending cached static frames
/// avoids cloning 100-400 KiB JPEG buffers.
#[derive(Serialize)]
struct BorrowedDesktopFrame<'a> {
    width: u32,
    height: u32,
    cursor: Option<(f32, f32)>,
    jpeg: &'a [u8],
}

struct CaptureReq {
    wait_ms: u32,
    quality: u8,
    force_keyframe: bool,
    bitrate_bps: Option<u32>,
}

enum CaptureWorkerMsg {
    Outcome {
        outcome: DesktopCaptureOutcome,
        dxgi_active: bool,
        h264_active: bool,
    },
    Err(String),
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Default)]
pub(super) struct Sender {
    pub(super) capable: bool,
    pub(super) outputs: Vec<DesktopOutput>,
    pub(super) allowed: bool,
    pub(super) status: Option<watch::Sender<DesktopStatus>>,
    generation: u64,
    streams: Vec<tokio::task::JoinHandle<()>>,
}

impl Sender {
    pub(super) fn stop(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        for task in self.streams.drain(..) {
            task.abort();
        }
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.stop();
    }
}

impl RuntimeInner {
    pub(super) fn desktop_outputs_ready(&self) -> bool {
        self.sender.capable
            && !self.sender.outputs.is_empty()
            && valid_screen(&self.local_screen)
            && self.local_screen.monitors.len() == self.sender.outputs.len()
            && self
                .sender
                .outputs
                .iter()
                .all(|o| self.local_screen.monitors.contains(&o.monitor))
    }

    pub(super) fn desktop_status(&self) -> DesktopStatus {
        if !self.sender.capable {
            DesktopStatus::Unsupported
        } else if self.paused {
            DesktopStatus::Paused
        } else if !self.desktop_outputs_ready() {
            DesktopStatus::NoDisplay
        } else if self.sender.allowed {
            DesktopStatus::Ready
        } else {
            DesktopStatus::NeedsConsent
        }
    }

    pub(super) fn report_desktop(&self) -> Result<(), String> {
        if !self.sender.capable {
            return Ok(());
        }
        // The writer coalesces status independently of the input queue.
        self.sender
            .status
            .as_ref()
            .ok_or("未连接主控")?
            .send(self.desktop_status())
            .map_err(|_| "主控状态通道已关闭".into())
    }
}

pub(super) fn screen_info_from_outputs(outputs: &[DesktopOutput]) -> Option<ScreenInfo> {
    if outputs.is_empty() || outputs.len() > MAX_HEADLESS_DISPLAYS {
        return None;
    }
    let mut monitors: Vec<MonitorRect> = outputs.iter().map(|o| o.monitor.clone()).collect();
    monitors.sort_by_key(|m| (m.x, m.y, !m.is_primary));
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for m in &monitors {
        min_x = min_x.min(m.x);
        min_y = min_y.min(m.y);
        max_x = max_x.max(m.x.checked_add(m.width)?);
        max_y = max_y.max(m.y.checked_add(m.height)?);
    }
    let screen = ScreenInfo {
        virtual_x: min_x,
        virtual_y: min_y,
        virtual_width: max_x.checked_sub(min_x)?,
        virtual_height: max_y.checked_sub(min_y)?,
        monitors,
    };
    valid_screen(&screen).then_some(screen)
}

#[derive(Debug, Clone)]
pub(super) struct ClientDisplaySyncOutcome {
    pub(super) changed: bool,
    pub(super) screen_update: Option<(mpsc::Sender<ControlMessage>, ScreenInfo)>,
    pub(super) auto_granted: bool,
    pub(super) new_monitor_count: usize,
    pub(super) prev_status: DesktopStatus,
    pub(super) next_status: DesktopStatus,
}

/// Atomically reconcile a connected Windows Client's `local_screen`, `sender.outputs`, and
/// `DesktopStatus` against a freshly sampled list of active desktop outputs.
///
/// Handles hot-plugging virtual/extended displays (0 -> 1, 1 -> 2, resolution/layout changes,
/// and 1 -> 0) without losing an existing session grant or getting stuck in `NoDisplay`.
pub(super) fn apply_client_desktop_outputs(
    g: &mut RuntimeInner,
    host_id: &str,
    fresh_outputs: Vec<DesktopOutput>,
    fallback_screen: Option<ScreenInfo>,
) -> ClientDisplaySyncOutcome {
    let prev_status = g.desktop_status();
    if g.role != DeviceRole::Client
        || !g.sender.capable
        || g.client_host_device_id.as_deref() != Some(host_id)
    {
        return ClientDisplaySyncOutcome {
            changed: false,
            screen_update: None,
            auto_granted: false,
            new_monitor_count: g.sender.outputs.len(),
            prev_status,
            next_status: prev_status,
        };
    }

    let (valid_outputs, next_screen) = match screen_info_from_outputs(&fresh_outputs) {
        Some(screen) => (fresh_outputs, Some(screen)),
        None => (Vec::new(), fallback_screen),
    };

    let outputs_changed = g.sender.outputs != valid_outputs;
    let screen_changed = next_screen
        .as_ref()
        .is_some_and(|screen| *screen != g.local_screen);
    let can_delayed_auto_grant = prev_status == DesktopStatus::NoDisplay
        && !g.sender.allowed
        && !valid_outputs.is_empty()
        && g.config.is_desktop_auto_allowed(host_id);

    if !outputs_changed && !screen_changed && !can_delayed_auto_grant {
        return ClientDisplaySyncOutcome {
            changed: false,
            screen_update: None,
            auto_granted: false,
            new_monitor_count: g.sender.outputs.len(),
            prev_status,
            next_status: prev_status,
        };
    }

    if outputs_changed {
        g.sender.stop();
        g.sender.outputs = valid_outputs;
    }
    let mut screen_update = None;
    if screen_changed {
        if let Some(screen) = next_screen {
            g.local_screen = screen.clone();
            if let Some(tx) = g.client_control_tx.clone() {
                screen_update = Some((tx, screen));
            }
        }
    }

    let mut auto_granted = false;
    if !g.desktop_outputs_ready() {
        g.sender.stop();
        g.sender.allowed = false;
    } else if can_delayed_auto_grant {
        g.sender.allowed = true;
        auto_granted = true;
    }

    let next_status = g.desktop_status();
    if next_status != prev_status {
        if g.report_desktop().is_err() && auto_granted {
            g.sender.allowed = false;
            auto_granted = false;
        }
    }

    ClientDisplaySyncOutcome {
        changed: true,
        screen_update,
        auto_granted,
        new_monitor_count: g.sender.outputs.len(),
        prev_status,
        next_status: g.desktop_status(),
    }
}

pub(super) fn valid_screen(screen: &ScreenInfo) -> bool {
    let mons = screen.monitors.as_slice();
    if mons.is_empty() || mons.len() > MAX_HEADLESS_DISPLAYS {
        return false;
    }
    if !mons.iter().any(|m| m.is_primary) {
        return false;
    }
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for m in mons {
        if !(2..=8192).contains(&m.width)
            || !(2..=8192).contains(&m.height)
            || (m.width as i64) * (m.height as i64) > 16_777_216
            || !m.scale_factor.is_finite()
            || m.scale_factor <= 0.0
        {
            return false;
        }
        let Some(right) = m.x.checked_add(m.width) else {
            return false;
        };
        let Some(bottom) = m.y.checked_add(m.height) else {
            return false;
        };
        min_x = min_x.min(m.x);
        min_y = min_y.min(m.y);
        max_x = max_x.max(right);
        max_y = max_y.max(bottom);
    }
    min_x == screen.virtual_x
        && min_y == screen.virtual_y
        && max_x.checked_sub(min_x) == Some(screen.virtual_width)
        && max_y.checked_sub(min_y) == Some(screen.virtual_height)
}

fn spawn_capture_worker(
    output: DesktopOutput,
    cfg: DesktopCaptureConfig,
) -> Result<(std::sync::mpsc::SyncSender<CaptureReq>, mpsc::Receiver<CaptureWorkerMsg>), String> {
    let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<CaptureReq>(1);
    let (res_tx, res_rx) = mpsc::channel::<CaptureWorkerMsg>(1);
    std::thread::Builder::new()
        .name("crosslink-desktop-cap".into())
        .spawn(move || {
            let mut capturer = match DesktopCapturer::new(output, cfg) {
                Ok(c) => c,
                Err(e) => {
                    let _ = res_tx.blocking_send(CaptureWorkerMsg::Err(e.to_string()));
                    return;
                }
            };
            while let Ok(req) = req_rx.recv() {
                if req.force_keyframe {
                    capturer.request_keyframe();
                }
                if let Some(bps) = req.bitrate_bps {
                    capturer.set_bitrate(bps);
                }
                let msg = match capturer.capture_next(req.wait_ms, req.quality) {
                    Ok(outcome) => CaptureWorkerMsg::Outcome {
                        outcome,
                        dxgi_active: capturer.is_dxgi_active(),
                        h264_active: capturer.is_h264_active(),
                    },
                    Err(e) => CaptureWorkerMsg::Err(e.to_string()),
                };
                if res_tx.blocking_send(msg).is_err() {
                    break;
                }
            }
        })
        .map_err(|_| "无法启动桌面采集线程".to_string())?;
    Ok((req_tx, res_rx))
}

impl KvmEngine {
    pub async fn allow_desktop(
        self: &Arc<Self>,
        allowed: bool,
        generation: String,
    ) -> Result<(), String> {
        let outputs = if allowed {
            crosslink_input::desktop_outputs()
        } else {
            Vec::new()
        };
        let (result, screen_update) = {
            let mut g = self.inner.write();
            if g.role != DeviceRole::Client || !g.sender.capable || generation != g.grant_id {
                return Err("连接已变化，请重新核对主控".into());
            }
            g.sender.stop();
            g.sender.allowed = false;
            let mut screen_update: Option<(mpsc::Sender<ControlMessage>, ScreenInfo)> = None;
            if allowed {
                if let Some(screen) = screen_info_from_outputs(&outputs) {
                    if g.local_screen != screen {
                        g.local_screen = screen.clone();
                        if let Some(tx) = g.client_control_tx.clone() {
                            screen_update = Some((tx, screen));
                        }
                    }
                    g.sender.outputs = outputs;
                } else {
                    g.sender.outputs.clear();
                }
            }
            let invalid = allowed && g.desktop_status() != DesktopStatus::NeedsConsent;
            g.sender.allowed = allowed && !invalid;
            let sent = g.report_desktop();
            if sent.is_err() {
                g.sender.allowed = false;
            }
            let res = if invalid {
                Err("请确认工作机已启用 1–4 块有效显示器（无物理屏幕时请启用虚拟显示器）".into())
            } else {
                sent
            };
            (res, screen_update)
        };
        if let Some((tx, screen)) = screen_update {
            let _ = tx.try_send(ControlMessage::ScreenUpdate(screen));
        }
        if !allowed {
            self.release_desktop_input();
        }
        self.emit_snapshot().await;
        result
    }

    /// Persist opt-in automatic headless desktop authorization for the currently connected
    /// PIN-verified Host so reboots and reconnects grant desktop sharing without manual clicks.
    pub async fn set_desktop_auto_allow(
        self: &Arc<Self>,
        enabled: bool,
        generation: String,
    ) -> Result<(), String> {
        let fresh_outputs = if enabled {
            crosslink_input::desktop_outputs()
        } else {
            Vec::new()
        };
        let (host_name, auto_activated, screen_update) = {
            let mut g = self.inner.write();
            if g.role != DeviceRole::Client || !g.sender.capable || generation != g.grant_id {
                return Err("连接已变化，请重新核对主控".into());
            }
            let Some(host_id) = g.client_host_device_id.clone() else {
                return Err("未连接主控".into());
            };
            let host_name = g
                .client_connected_host
                .clone()
                .unwrap_or_else(|| "主控端".into());
            let mut next_cfg = g.config.clone();
            next_cfg.set_desktop_auto_allowed(&host_id, enabled);
            next_cfg
                .save_to(&self.config_file)
                .map_err(|e| format!("保存自动授权配置失败: {e}"))?;
            g.config = next_cfg;

            let mut auto_activated = false;
            let mut screen_update: Option<(mpsc::Sender<ControlMessage>, ScreenInfo)> = None;
            if enabled {
                if let Some(screen) = screen_info_from_outputs(&fresh_outputs) {
                    if g.local_screen != screen {
                        g.local_screen = screen.clone();
                        if let Some(tx) = g.client_control_tx.clone() {
                            screen_update = Some((tx, screen));
                        }
                    }
                    g.sender.outputs = fresh_outputs;
                }
                if !g.sender.allowed && g.desktop_outputs_ready() {
                    g.sender.allowed = true;
                    if g.report_desktop().is_err() {
                        g.sender.allowed = false;
                    } else {
                        auto_activated = true;
                    }
                }
            }
            (host_name, auto_activated, screen_update)
        };
        if let Some((tx, screen)) = screen_update {
            let _ = tx.try_send(ControlMessage::ScreenUpdate(screen));
        }
        tracing::info!(
            target: "crosslink_audit",
            event = "desktop.auto_allow",
            enabled,
            auto_activated
        );
        if enabled {
            self.push_log(
                "desktop.auto_allow_on",
                "info",
                format!("已开启无屏自动授权：重启或重连 {host_name} 时将自动允许桌面共享"),
            );
        } else {
            self.push_log(
                "desktop.auto_allow_off",
                "info",
                format!("已关闭对 {host_name} 的无屏自动授权"),
            );
        }
        self.emit_snapshot().await;
        Ok(())
    }

    fn release_desktop_input(&self) {
        if let Some(injector) = self.client_injector.read().as_ref() {
            if injector.release_all().is_err() {
                tracing::trace!(target: "crosslink_count", inject_failed = 1u64);
            }
        }
    }

    pub(super) fn desktop_request(
        self: &Arc<Self>,
        source: &mpsc::Sender<ControlMessage>,
        request: Option<[u8; 32]>,
    ) {
        self.start_desktop_streams(source, request.map(|k| (k, 1)));
    }

    pub(super) fn desktop_request_multi(
        self: &Arc<Self>,
        source: &mpsc::Sender<ControlMessage>,
        key: [u8; 32],
        count: u8,
    ) {
        let clamped = (count as usize).clamp(1, MAX_HEADLESS_DISPLAYS);
        self.start_desktop_streams(source, Some((key, clamped)));
    }

    fn start_desktop_streams(
        self: &Arc<Self>,
        source: &mpsc::Sender<ControlMessage>,
        request: Option<([u8; 32], usize)>,
    ) {
        let mut g = self.inner.write();
        if !g
            .client_control_tx
            .as_ref()
            .is_some_and(|tx| tx.same_channel(source))
        {
            return;
        }
        g.sender.stop();
        let Some((key, requested_count)) = request else {
            let release = g.client_is_focused;
            g.client_is_focused = false;
            drop(g);
            if release {
                self.release_desktop_input();
            }
            return;
        };
        let generation = g.sender.generation;
        if g.desktop_status() != DesktopStatus::Ready {
            return;
        }
        if g.sender.outputs.is_empty() {
            return;
        }
        let all_outputs = g.sender.outputs.clone();
        let selected: Vec<DesktopOutput> = if requested_count <= 1 {
            all_outputs
                .iter()
                .find(|o| o.monitor.is_primary)
                .cloned()
                .or_else(|| all_outputs.first().cloned())
                .into_iter()
                .collect()
        } else {
            all_outputs
                .iter()
                .take(requested_count.min(MAX_HEADLESS_DISPLAYS))
                .cloned()
                .collect()
        };
        if selected.is_empty() {
            return;
        }
        let Some(host) = g.client_host_device_id.clone() else {
            return;
        };
        let addr = g.config.last_host_addr.clone();
        let total_displays = selected.len();
        for (display_index, output) in selected.into_iter().enumerate() {
            let engine = self.clone();
            let tx = source.clone();
            let addr_c = addr.clone();
            let host_c = host.clone();
            let expected_outputs = all_outputs.clone();
            g.sender.streams.push(tokio::spawn(async move {
                if let Err(err) = engine
                    .send_desktop(addr_c, host_c.clone(), output, display_index, total_displays, key)
                    .await
                {
                    let reason = classify_desktop_send_error(&err);
                    if reason != "peer_closed" {
                        tracing::warn!(
                            target: "crosslink_audit",
                            event = "desktop.send_failed",
                            display = display_index as u64,
                            reason
                        );
                        engine.push_log(
                            "desktop.send_failed",
                            "warn",
                            format!("无屏画面发送中断 (屏 #{}): {err}", display_index + 1),
                        );
                    }
                    let fresh_outputs = crosslink_input::desktop_outputs();
                    if fresh_outputs != expected_outputs {
                        let fallback_screen = fresh_outputs.is_empty().then(get_screen_info);
                        let outcome = {
                            let mut g = engine.inner.write();
                            if g.sender.generation == generation
                                && g.client_control_tx
                                    .as_ref()
                                    .is_some_and(|s| s.same_channel(&tx))
                            {
                                Some(apply_client_desktop_outputs(
                                    &mut g,
                                    &host_c,
                                    fresh_outputs,
                                    fallback_screen,
                                ))
                            } else {
                                None
                            }
                        };
                        if let Some(outcome) = outcome {
                            if let Some((ctrl_tx, screen)) = outcome.screen_update {
                                let _ = ctrl_tx.try_send(ControlMessage::ScreenUpdate(screen));
                            }
                        }
                    }
                    engine.emit_snapshot().await;
                }
            }));
        }
    }

    async fn send_desktop(
        &self,
        addr: String,
        host: String,
        output: DesktopOutput,
        display_index: usize,
        total_displays: usize,
        key: [u8; 32],
    ) -> Result<(), String> {
        let (identity, screen, pin) = self.local_identity();
        let connect = connect_handshake(&addr, ChannelKind::Desktop, identity, screen, &pin);
        let mut conn = timeout(IO_LIMIT, connect)
            .await
            .map_err(|_| "画面通道超时")?
            .map_err(|_| "画面握手失败")?;
        if !conn.desktop_capable || conn.peer_identity.device_id != host {
            return Err("主控不匹配".into());
        }
        let (sender_tag, receiver_tag) = desktop_auth_tags(display_index);
        // Prove that the encrypted video connection terminates at the same
        // endpoint as the control channel before sending any pixels.
        let proof = compute_auth_proof(&key, &conn.binding, "", &sender_tag);
        timeout(IO_LIMIT, conn.writer.send(&proof))
            .await
            .map_err(|_| "确认超时")?
            .map_err(|_| "发送确认失败")?;
        let response = timeout(IO_LIMIT, conn.reader.recv::<[u8; 32]>())
            .await
            .map_err(|_| "确认超时")?
            .map_err(|_| "确认失败")?;
        let expected = compute_auth_proof(&key, &conn.binding, "", &receiver_tag);
        verify_auth_proof(&expected, &response).map_err(|_| "画面请求已失效")?;

        if conn.desktop_v2_capable {
            self.send_desktop_v2(conn, output, display_index, total_displays)
                .await
        } else {
            self.send_desktop_v1(conn, output).await
        }
    }

    /// Full-duplex Desktop Stream v2+: GPU/SW H.264 @ up to 60fps + 4:4:4/PNG sharp stills
    /// + sliding-window pipelining (eliminates per-frame stop-and-wait RTT stall).
    async fn send_desktop_v2(
        &self,
        mut conn: HandshakedConnection,
        output: DesktopOutput,
        display_index: usize,
        total_displays: usize,
    ) -> Result<(), String> {
        let stream_cfg = timeout(IO_LIMIT, conn.reader.recv::<DesktopStreamConfig>())
            .await
            .map_err(|_| "协商超时")?
            .map_err(|_| "协商失败")?;

        let target_fps = stream_cfg.target_fps.clamp(15, 120);
        let min_frame_interval = Duration::from_micros(1_000_000 / target_fps as u64);
        let cap_cfg = DesktopCaptureConfig {
            max_width: stream_cfg.max_width.clamp(640, 3840),
            max_height: stream_cfg.max_height.clamp(480, 2160),
            prefer_h264: stream_cfg.supports_h264,
            allow_lossless_patches: conn.desktop_v3_capable,
            target_fps,
        };
        // Only display 0 samples the global Windows cursor shape so parallel streams don't duplicate packets.
        let v4_capable = conn.desktop_v4_capable && display_index == 0;
        let (req_tx, mut res_rx) = spawn_capture_worker(output.clone(), cap_cfg)?;
        let mut cursor_sampler = CursorShapeSampler::new();

        let HandshakedConnection {
            mut reader,
            mut writer,
            ..
        } = conn;

        let acked_seq = Arc::new(AtomicU64::new(0));
        let force_keyframe = Arc::new(AtomicBool::new(false));
        let peer_closed = Arc::new(AtomicBool::new(false));
        let ack_notify = Arc::new(Notify::new());

        let ack_seq_c = Arc::clone(&acked_seq);
        let force_kf_c = Arc::clone(&force_keyframe);
        let closed_c = Arc::clone(&peer_closed);
        let notify_c = Arc::clone(&ack_notify);
        let _ack_guard = AbortOnDrop(tokio::spawn(async move {
            loop {
                match reader.recv::<DesktopFeedback>().await {
                    Ok(DesktopFeedback::Ack { seq }) => {
                        ack_seq_c.fetch_max(seq, Ordering::Release);
                        notify_c.notify_one();
                    }
                    Ok(DesktopFeedback::RequestKeyFrame) => {
                        force_kf_c.store(true, Ordering::Release);
                        notify_c.notify_one();
                    }
                    Err(_) => {
                        closed_c.store(true, Ordering::Release);
                        notify_c.notify_one();
                        break;
                    }
                }
            }
        }));

        let mut sent_seq: u64 = 0;
        let mut last_cursor: Option<(f32, f32)> = None;
        let mut last_send = Instant::now() - KEEPALIVE_INTERVAL;
        let mut quality: u8 = INITIAL_JPEG_QUALITY;
        let mut ewma_send_ms: f64 = 4.0;
        let single_max = default_v2_bitrate(
            output.monitor.width.max(2) as u32,
            output.monitor.height.max(2) as u32,
            cap_cfg.max_width,
            cap_cfg.max_height,
        );
        let max_bitrate = match total_displays {
            0 | 1 => single_max,
            2 => single_max.min(50_000_000),
            _ => single_max.min(35_000_000),
        };
        let mut bitrate_bps = max_bitrate;
        let mut last_applied_bitrate = bitrate_bps;
        let mut has_sent_visual = false;

        loop {
            if peer_closed.load(Ordering::Acquire) {
                return Err("已停止显示".into());
            }

            // Sliding-window backpressure: allow up to MAX_IN_FLIGHT_PACKETS in flight so normal
            // frames never stall on RTT, while congested Wi-Fi cannot build multi-second queues.
            while sent_seq.saturating_sub(acked_seq.load(Ordering::Acquire)) >= MAX_IN_FLIGHT_PACKETS {
                if peer_closed.load(Ordering::Acquire) {
                    return Err("已停止显示".into());
                }
                let notified = ack_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if sent_seq.saturating_sub(acked_seq.load(Ordering::Acquire)) < MAX_IN_FLIGHT_PACKETS
                    || peer_closed.load(Ordering::Acquire)
                {
                    break;
                }
                timeout(IO_LIMIT, notified)
                    .await
                    .map_err(|_| "帧确认超时")?;
            }

            let cycle_start = Instant::now();
            let wait_ms = if !has_sent_visual { 16 } else { 12 };
            let kf_req = force_keyframe.swap(false, Ordering::AcqRel);
            let set_br = if bitrate_bps.abs_diff(last_applied_bitrate) >= 1_500_000 {
                last_applied_bitrate = bitrate_bps;
                Some(bitrate_bps)
            } else {
                None
            };
            if req_tx
                .send(CaptureReq {
                    wait_ms,
                    quality,
                    force_keyframe: kf_req,
                    bitrate_bps: set_br,
                })
                .is_err()
            {
                return Err("采集线程已退出".into());
            }
            let Some(worker_msg) = res_rx.recv().await else {
                return Err("采集任务中断".into());
            };
            let (outcome, dxgi_active, h264_active) = match worker_msg {
                CaptureWorkerMsg::Outcome {
                    outcome,
                    dxgi_active,
                    h264_active,
                } => (outcome, dxgi_active, h264_active),
                CaptureWorkerMsg::Err(e) => return Err(e),
            };

            let cursor = sample_cursor(&output);
            if v4_capable {
                if let Some(shape) = cursor_sampler.sample_if_changed() {
                    sent_seq += 1;
                    let shape_pkt = DesktopPacket::CursorShape {
                        seq: sent_seq,
                        shape,
                    };
                    timeout(IO_LIMIT, writer.send(&shape_pkt))
                        .await
                        .map_err(|_| "画面发送超时")?
                        .map_err(|_| "画面中断")?;
                }
            }
            let packet = match outcome {
                DesktopCaptureOutcome::Frame(DesktopFramePayload::H264 {
                    width,
                    height,
                    timestamp_us,
                    is_keyframe,
                    data,
                }) => {
                    tracing::trace!(
                        target: "crosslink_count",
                        frames_encoded = 1u64,
                        encode_us = cycle_start.elapsed().as_micros() as u64
                    );
                    sent_seq += 1;
                    has_sent_visual = true;
                    Some(DesktopPacket::H264 {
                        seq: sent_seq,
                        width,
                        height,
                        timestamp_us,
                        is_keyframe,
                        cursor,
                        data,
                    })
                }
                DesktopCaptureOutcome::Frame(DesktopFramePayload::Jpeg {
                    width,
                    height,
                    data,
                    is_still_refresh,
                }) => {
                    tracing::trace!(
                        target: "crosslink_count",
                        frames_encoded = 1u64,
                        encode_us = cycle_start.elapsed().as_micros() as u64
                    );
                    sent_seq += 1;
                    has_sent_visual = true;
                    Some(DesktopPacket::Jpeg {
                        seq: sent_seq,
                        width,
                        height,
                        is_still_refresh,
                        cursor,
                        data,
                    })
                }
                DesktopCaptureOutcome::Frame(DesktopFramePayload::Patch {
                    frame_w,
                    frame_h,
                    x,
                    y,
                    width,
                    height,
                    is_png,
                    data,
                }) => {
                    tracing::trace!(
                        target: "crosslink_count",
                        frames_encoded = 1u64,
                        encode_us = cycle_start.elapsed().as_micros() as u64
                    );
                    sent_seq += 1;
                    has_sent_visual = true;
                    Some(DesktopPacket::Patch {
                        seq: sent_seq,
                        frame_w,
                        frame_h,
                        x,
                        y,
                        width,
                        height,
                        is_png,
                        cursor,
                        data,
                    })
                }
                DesktopCaptureOutcome::Unchanged => {
                    if has_sent_visual {
                        let cursor_moved = cursor != last_cursor;
                        if (cursor_moved && last_send.elapsed() >= CURSOR_ONLY_INTERVAL)
                            || last_send.elapsed() >= KEEPALIVE_INTERVAL
                        {
                            sent_seq += 1;
                            Some(DesktopPacket::Heartbeat {
                                seq: sent_seq,
                                cursor,
                            })
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
            };

            if let Some(pkt) = packet {
                let is_visual = !matches!(pkt, DesktopPacket::Heartbeat { .. });
                let send_start = Instant::now();
                timeout(IO_LIMIT, writer.send(&pkt))
                    .await
                    .map_err(|_| "画面发送超时")?
                    .map_err(|_| "画面中断")?;
                tracing::trace!(target: "crosslink_count", frame_sent = 1u64);
                let send_ms = send_start.elapsed().as_secs_f64() * 1000.0;
                if is_visual {
                    ewma_send_ms = ewma_send_ms * 0.75 + send_ms * 0.25;
                    let in_flight = sent_seq.saturating_sub(acked_seq.load(Ordering::Acquire));
                    if h264_active {
                        bitrate_bps = adapt_bitrate(bitrate_bps, max_bitrate, ewma_send_ms, in_flight);
                    } else {
                        quality = adapt_quality(quality, ewma_send_ms + (in_flight as f64) * 6.0);
                    }
                }
                last_cursor = cursor;
                last_send = Instant::now();

                let elapsed = cycle_start.elapsed();
                if elapsed < min_frame_interval {
                    tokio::time::sleep(min_frame_interval - elapsed).await;
                }
            } else if !dxgi_active {
                let elapsed = cycle_start.elapsed();
                let idle_step = Duration::from_millis(12);
                if elapsed < idle_step {
                    tokio::time::sleep(idle_step - elapsed).await;
                }
            }
        }
    }

    /// Backwards-compatible v1 sender for older Host peers (v0.3.7/v0.3.8) using sharp 4:4:4 JPEG.
    async fn send_desktop_v1(
        &self,
        mut conn: HandshakedConnection,
        output: DesktopOutput,
    ) -> Result<(), String> {
        let cap_cfg = DesktopCaptureConfig {
            max_width: 1920,
            max_height: 1080,
            prefer_h264: false,
            allow_lossless_patches: false,
            target_fps: 60,
        };
        let (req_tx, mut res_rx) = spawn_capture_worker(output.clone(), cap_cfg)?;

        let mut cached: Option<(u32, u32, Vec<u8>)> = None;
        let mut last_cursor: Option<(f32, f32)> = None;
        let mut last_send = Instant::now() - KEEPALIVE_INTERVAL;
        let mut quality: u8 = INITIAL_JPEG_QUALITY;
        let mut ewma_net_ms: f64 = 5.0;
        let min_frame_interval = Duration::from_millis(16);

        loop {
            let cycle_start = Instant::now();
            let wait_ms = if cached.is_none() { 16 } else { 12 };
            if req_tx
                .send(CaptureReq {
                    wait_ms,
                    quality,
                    force_keyframe: false,
                    bitrate_bps: None,
                })
                .is_err()
            {
                return Err("采集线程已退出".into());
            }
            let Some(worker_msg) = res_rx.recv().await else {
                return Err("采集任务中断".into());
            };
            let (outcome, dxgi_active) = match worker_msg {
                CaptureWorkerMsg::Outcome {
                    outcome,
                    dxgi_active,
                    ..
                } => (outcome, dxgi_active),
                CaptureWorkerMsg::Err(e) => return Err(e),
            };

            let cursor = sample_cursor(&output);
            let mut should_send = false;
            match outcome {
                DesktopCaptureOutcome::Frame(DesktopFramePayload::Jpeg {
                    width,
                    height,
                    data,
                    ..
                }) => {
                    tracing::trace!(
                        target: "crosslink_count",
                        frames_encoded = 1u64,
                        encode_us = cycle_start.elapsed().as_micros() as u64
                    );
                    cached = Some((width, height, data));
                    should_send = true;
                }
                DesktopCaptureOutcome::Frame(DesktopFramePayload::H264 { .. })
                | DesktopCaptureOutcome::Frame(DesktopFramePayload::Patch { .. }) => {}
                DesktopCaptureOutcome::Unchanged => {
                    if cached.is_some() {
                        let cursor_moved = cursor != last_cursor;
                        if (cursor_moved && last_send.elapsed() >= CURSOR_ONLY_INTERVAL)
                            || last_send.elapsed() >= KEEPALIVE_INTERVAL
                        {
                            should_send = true;
                        }
                    }
                }
            }

            if should_send {
                if let Some((width, height, ref jpeg)) = cached {
                    let wire = BorrowedDesktopFrame {
                        width,
                        height,
                        cursor,
                        jpeg,
                    };
                    let net_start = Instant::now();
                    timeout(IO_LIMIT, conn.writer.send(&wire))
                        .await
                        .map_err(|_| "画面发送超时")?
                        .map_err(|_| "画面中断")?;
                    timeout(IO_LIMIT, conn.reader.recv::<()>())
                        .await
                        .map_err(|_| "帧确认超时")?
                        .map_err(|_| "已停止显示")?;
                    tracing::trace!(target: "crosslink_count", frame_sent = 1u64);
                    let net_ms = net_start.elapsed().as_secs_f64() * 1000.0;
                    ewma_net_ms = ewma_net_ms * 0.75 + net_ms * 0.25;
                    quality = adapt_quality(quality, ewma_net_ms);
                    last_cursor = cursor;
                    last_send = Instant::now();
                }
                let elapsed = cycle_start.elapsed();
                if elapsed < min_frame_interval {
                    tokio::time::sleep(min_frame_interval - elapsed).await;
                }
            } else if !dxgi_active {
                let elapsed = cycle_start.elapsed();
                let idle_step = Duration::from_millis(12);
                if elapsed < idle_step {
                    tokio::time::sleep(idle_step - elapsed).await;
                }
            }
        }
    }

    pub(super) async fn receive_desktop(&self, mut conn: HandshakedConnection) {
        let peer = &conn.peer_identity.device_id;
        let proof = match timeout(IO_LIMIT, conn.reader.recv::<[u8; 32]>()).await {
            Ok(Ok(p)) => p,
            Ok(Err(_)) => {
                tracing::warn!(
                    target: "crosslink_audit",
                    event = "desktop.recv_ended",
                    reason = "auth_eof",
                    frames = 0u64
                );
                return;
            }
            Err(_) => {
                tracing::warn!(
                    target: "crosslink_audit",
                    event = "desktop.recv_ended",
                    reason = "auth_timeout",
                    frames = 0u64
                );
                return;
            }
        };
        let (key, display_index) = {
            let mut g = self.inner.write();
            let Some(p) = g.peers.get(peer) else {
                return;
            };
            if !conn.desktop_capable || p.ip != conn.peer_addr.ip().to_string() {
                tracing::warn!(
                    target: "crosslink_audit",
                    event = "desktop.recv_ended",
                    reason = "peer_mismatch",
                    frames = 0u64
                );
                return;
            }
            let Some(view) = g.viewer.as_mut() else {
                return;
            };
            if view.peer != *peer {
                return;
            }
            let mut matched = None;
            for (idx, disp) in view.displays.iter_mut().enumerate() {
                if disp.connected {
                    continue;
                }
                let (sender_tag, _) = desktop_auth_tags(idx);
                let expected = compute_auth_proof(&view.key, &conn.binding, "", &sender_tag);
                if verify_auth_proof(&expected, &proof).is_ok() {
                    disp.connected = true;
                    matched = Some(idx);
                    break;
                }
            }
            let Some(idx) = matched else {
                tracing::warn!(
                    target: "crosslink_audit",
                    event = "desktop.recv_ended",
                    reason = "auth_mismatch",
                    frames = 0u64
                );
                return;
            };
            (view.key, idx)
        };
        let (_, receiver_tag) = desktop_auth_tags(display_index);
        let response = compute_auth_proof(&key, &conn.binding, "", &receiver_tag);
        if !matches!(timeout(IO_LIMIT, conn.writer.send(&response)).await, Ok(Ok(()))) {
            tracing::warn!(
                target: "crosslink_audit",
                event = "desktop.recv_ended",
                display = display_index as u64,
                reason = "response_send_failed",
                frames = 0u64
            );
            self.end_display_stream(key, display_index, "response_send_failed");
            return;
        }

        if conn.desktop_v2_capable {
            self.receive_desktop_v2(conn, key, display_index).await;
        } else {
            self.receive_desktop_v1(conn, key, display_index).await;
        }
    }

    async fn receive_desktop_v2(
        &self,
        mut conn: HandshakedConnection,
        key: [u8; 32],
        display_index: usize,
    ) {
        let cfg = self.desktop_stream_config_for(display_index).await;
        if !matches!(timeout(IO_LIMIT, conn.writer.send(&cfg)).await, Ok(Ok(()))) {
            tracing::warn!(
                target: "crosslink_audit",
                event = "desktop.recv_ended",
                display = display_index as u64,
                reason = "cfg_send_failed",
                frames = 0u64
            );
            self.end_display_stream(key, display_index, "cfg_send_failed");
            return;
        }

        let HandshakedConnection {
            mut reader,
            mut writer,
            ..
        } = conn;

        let (fb_tx, mut fb_rx) = mpsc::channel::<DesktopFeedback>(32);
        {
            let mut g = self.inner.write();
            if let Some(disp) = g
                .viewer
                .as_mut()
                .filter(|v| v.key == key)
                .and_then(|v| v.displays.get_mut(display_index))
            {
                disp.feedback_tx = Some(fb_tx.clone());
            } else {
                return;
            }
        }

        let _fb_guard = AbortOnDrop(tokio::spawn(async move {
            while let Some(fb) = fb_rx.recv().await {
                if !matches!(timeout(IO_LIMIT, writer.send(&fb)).await, Ok(Ok(()))) {
                    break;
                }
            }
        }));

        let mut received_frames = 0u64;
        let end_reason: &'static str;
        loop {
            let packet = match timeout(IO_LIMIT, reader.recv::<DesktopPacket>()).await {
                Ok(Ok(p)) => p,
                Ok(Err(_)) => {
                    end_reason = "recv_eof";
                    break;
                }
                Err(_) => {
                    end_reason = "recv_timeout";
                    break;
                }
            };
            if !valid_packet(&packet) {
                end_reason = "invalid_packet";
                break;
            }
            let wire_seq = match &packet {
                DesktopPacket::H264 { seq, .. }
                | DesktopPacket::Jpeg { seq, .. }
                | DesktopPacket::Heartbeat { seq, .. }
                | DesktopPacket::Patch { seq, .. }
                | DesktopPacket::CursorShape { seq, .. } => *seq,
            };
            let _ = fb_tx.try_send(DesktopFeedback::Ack { seq: wire_seq });
            if let DesktopPacket::CursorShape { shape, .. } = packet {
                let valid_view = {
                    let mut g = self.inner.write();
                    let Some(disp) = g
                        .viewer
                        .as_mut()
                        .filter(|v| v.key == key)
                        .and_then(|v| v.displays.get_mut(display_index))
                    else {
                        return;
                    };
                    disp.received = Instant::now();
                    true
                };
                if valid_view {
                    self.update_desktop_cursor_shape(shape);
                }
                continue;
            }
            if !matches!(packet, DesktopPacket::Heartbeat { .. }) {
                received_frames += 1;
            }
            let notify = {
                let mut g = self.inner.write();
                let Some(disp) = g
                    .viewer
                    .as_mut()
                    .filter(|v| v.key == key)
                    .and_then(|v| v.displays.get_mut(display_index))
                else {
                    return;
                };
                disp.push_v2_packet(packet);
                Arc::clone(&disp.frame_notify)
            };
            notify.notify_waiters();
        }
        if self
            .inner
            .read()
            .viewer
            .as_ref()
            .is_some_and(|v| v.key == key)
        {
            tracing::warn!(
                target: "crosslink_audit",
                event = "desktop.recv_ended",
                display = display_index as u64,
                reason = end_reason,
                frames = received_frames
            );
        }
        self.end_display_stream(key, display_index, end_reason);
    }

    async fn receive_desktop_v1(
        &self,
        mut conn: HandshakedConnection,
        key: [u8; 32],
        display_index: usize,
    ) {
        let mut received_frames = 0u64;
        let end_reason: &'static str;
        loop {
            let frame = match timeout(IO_LIMIT, conn.reader.recv::<DesktopFrame>()).await {
                Ok(Ok(f)) => f,
                Ok(Err(_)) => {
                    end_reason = "recv_eof";
                    break;
                }
                Err(_) => {
                    end_reason = "recv_timeout";
                    break;
                }
            };
            if !valid_frame(&frame) {
                end_reason = "invalid_frame";
                break;
            }
            received_frames += 1;
            let notify = {
                let mut g = self.inner.write();
                let Some(disp) = g
                    .viewer
                    .as_mut()
                    .filter(|v| v.key == key)
                    .and_then(|v| v.displays.get_mut(display_index))
                else {
                    return;
                };
                disp.push_v1_frame(Arc::new(frame));
                Arc::clone(&disp.frame_notify)
            };
            notify.notify_waiters();
            if !matches!(timeout(IO_LIMIT, conn.writer.send(&())).await, Ok(Ok(()))) {
                end_reason = "ack_send_failed";
                break;
            }
        }
        if self
            .inner
            .read()
            .viewer
            .as_ref()
            .is_some_and(|v| v.key == key)
        {
            tracing::warn!(
                target: "crosslink_audit",
                event = "desktop.recv_ended",
                display = display_index as u64,
                reason = end_reason,
                frames = received_frames
            );
        }
        self.end_display_stream(key, display_index, end_reason);
    }
}

pub(super) fn classify_desktop_send_error(err: &str) -> &'static str {
    if err.contains("RDP") {
        "rdp_suspended"
    } else if err.contains("锁屏") || err.contains("安全桌面") || err.contains("UAC") {
        "secure_desktop"
    } else if err.contains("显示输出已改变") {
        "output_changed"
    } else if err.contains("BitBlt") {
        "bitblt_failed"
    } else if err.contains("已停止显示") || err.contains("画面中断") {
        "peer_closed"
    } else if err.contains("超时") {
        "timeout"
    } else if err.contains("握手") || err.contains("确认") || err.contains("主控不匹配") || err.contains("画面请求已失效") {
        "auth_failed"
    } else if err.contains("协商") {
        "negotiation_failed"
    } else if err.contains("采集") {
        "capture_failed"
    } else {
        "other"
    }
}

fn sample_cursor(output: &DesktopOutput) -> Option<(f32, f32)> {
    let (x, y) = get_cursor_position();
    let m = &output.monitor;
    let cursor = (
        x.saturating_sub(m.x) as f32 / (m.width - 1).max(1) as f32,
        y.saturating_sub(m.y) as f32 / (m.height - 1).max(1) as f32,
    );
    Some(cursor).filter(in_bounds)
}

fn default_v2_bitrate(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> u32 {
    let w = src_w.min(max_w);
    let h = src_h.min(max_h);
    let pixels = (w as u64) * (h as u64);
    if pixels >= 3840 * 2000 {
        80_000_000
    } else if pixels >= 2560 * 1400 {
        60_000_000
    } else if pixels >= 1920 * 1000 {
        45_000_000
    } else {
        28_000_000
    }
}

fn adapt_bitrate(current: u32, max_bps: u32, ewma_send_ms: f64, in_flight: u64) -> u32 {
    let min_bps = 10_000_000u32.min(max_bps);
    if in_flight >= 3 || ewma_send_ms > 24.0 {
        ((current as f64) * 0.82).round().max(min_bps as f64) as u32
    } else if in_flight >= 2 || ewma_send_ms > 14.0 {
        ((current as f64) * 0.92).round().max(min_bps as f64) as u32
    } else if in_flight <= 1 && ewma_send_ms < 7.0 {
        (current + 3_000_000).min(max_bps)
    } else {
        current
    }
}

fn adapt_quality(current: u8, ewma_net_ms: f64) -> u8 {
    if ewma_net_ms > 28.0 {
        current.saturating_sub(4).max(MIN_JPEG_QUALITY)
    } else if ewma_net_ms > 16.0 {
        current.saturating_sub(2).max(72)
    } else if ewma_net_ms < 9.0 {
        (current + 1).min(MAX_JPEG_QUALITY)
    } else {
        current
    }
}

fn in_bounds(&(x, y): &(f32, f32)) -> bool {
    (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)
}

fn has_annexb_start_code(data: &[u8]) -> bool {
    data.windows(3).take(64).any(|w| w == [0, 0, 1])
}

pub(super) fn valid_packet(pkt: &DesktopPacket) -> bool {
    match pkt {
        DesktopPacket::H264 {
            width,
            height,
            cursor,
            data,
            ..
        } => {
            (2..=3840).contains(width)
                && (2..=2160).contains(height)
                && (*width as u64) * (*height as u64) <= 8_388_608
                && !data.is_empty()
                && data.len() <= 8 * 1024 * 1024
                && !cursor.as_ref().is_some_and(|xy| !in_bounds(xy))
                && has_annexb_start_code(data)
        }
        DesktopPacket::Jpeg {
            width,
            height,
            cursor,
            data,
            ..
        } => {
            if !(2..=3840).contains(width)
                || !(2..=2160).contains(height)
                || (*width as u64) * (*height as u64) > 8_388_608
                || data.is_empty()
                || data.len() > 8 * 1024 * 1024
                || cursor.as_ref().is_some_and(|xy| !in_bounds(xy))
            {
                return false;
            }
            image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Jpeg)
                .into_dimensions()
                .ok()
                == Some((*width, *height))
        }
        DesktopPacket::Heartbeat { cursor, .. } => {
            !cursor.as_ref().is_some_and(|xy| !in_bounds(xy))
        }
        DesktopPacket::Patch {
            frame_w,
            frame_h,
            x,
            y,
            width,
            height,
            is_png,
            cursor,
            data,
            ..
        } => {
            if !(2..=3840).contains(frame_w)
                || !(2..=2160).contains(frame_h)
                || (*frame_w as u64) * (*frame_h as u64) > 8_388_608
                || *width == 0
                || *height == 0
                || x.checked_add(*width).is_none_or(|end| end > *frame_w)
                || y.checked_add(*height).is_none_or(|end| end > *frame_h)
                || data.is_empty()
                || data.len() > 8 * 1024 * 1024
                || cursor.as_ref().is_some_and(|xy| !in_bounds(xy))
            {
                return false;
            }
            let fmt = if *is_png {
                image::ImageFormat::Png
            } else {
                image::ImageFormat::Jpeg
            };
            image::ImageReader::with_format(std::io::Cursor::new(data), fmt)
                .into_dimensions()
                .ok()
                == Some((*width, *height))
        }
        DesktopPacket::CursorShape { shape, .. } => match shape {
            DesktopCursorShape::Custom {
                hotspot_x,
                hotspot_y,
                width,
                height,
                png,
            } => {
                if !(1..=128).contains(width)
                    || !(1..=128).contains(height)
                    || *hotspot_x >= *width
                    || *hotspot_y >= *height
                    || png.is_empty()
                    || png.len() > 64 * 1024
                {
                    return false;
                }
                image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png)
                    .into_dimensions()
                    .ok()
                    == Some((*width as u32, *height as u32))
            }
            _ => true,
        },
    }
}

pub(super) fn valid_frame(frame: &DesktopFrame) -> bool {
    if !(1..=1920).contains(&frame.width)
        || !(1..=8192).contains(&frame.height)
        || frame.width * frame.height > 8_388_608
        || frame.jpeg.len() > 8 * 1024 * 1024
        || frame.cursor.as_ref().is_some_and(|xy| !in_bounds(xy))
    {
        return false;
    }
    image::ImageReader::with_format(std::io::Cursor::new(&frame.jpeg), image::ImageFormat::Jpeg)
        .into_dimensions()
        .ok()
        == Some((frame.width, frame.height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crosslink_protocol::{decode_message, encode_message};

    #[test]
    fn borrowed_desktop_frame_matches_owned_wire_format() {
        let owned = DesktopFrame {
            width: 1920,
            height: 1080,
            cursor: Some((0.42, 0.73)),
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4, 0xFF, 0xD9],
        };
        let borrowed = BorrowedDesktopFrame {
            width: owned.width,
            height: owned.height,
            cursor: owned.cursor,
            jpeg: &owned.jpeg,
        };
        let owned_bytes = encode_message(&owned).unwrap();
        let borrowed_bytes = encode_message(&borrowed).unwrap();
        assert_eq!(owned_bytes, borrowed_bytes);
        let decoded: DesktopFrame = decode_message(&borrowed_bytes).unwrap();
        assert_eq!(decoded.width, owned.width);
        assert_eq!(decoded.height, owned.height);
        assert_eq!(decoded.cursor, owned.cursor);
        assert_eq!(decoded.jpeg, owned.jpeg);
    }

    #[test]
    fn adaptive_quality_scales_down_under_congestion_and_recovers() {
        let mut q = INITIAL_JPEG_QUALITY;
        for _ in 0..10 {
            q = adapt_quality(q, 35.0);
        }
        assert_eq!(q, MIN_JPEG_QUALITY);
        for _ in 0..30 {
            q = adapt_quality(q, 4.0);
        }
        assert_eq!(q, MAX_JPEG_QUALITY);
    }

    #[test]
    fn adaptive_bitrate_backs_off_and_recovers() {
        let max_bps = 60_000_000;
        let mut br = max_bps;
        for _ in 0..20 {
            br = adapt_bitrate(br, max_bps, 28.0, 3);
        }
        assert_eq!(br, 10_000_000);
        for _ in 0..30 {
            br = adapt_bitrate(br, max_bps, 3.0, 0);
        }
        assert_eq!(br, max_bps);
    }

    #[test]
    fn classifies_desktop_send_errors_accurately() {
        assert_eq!(
            classify_desktop_send_error("RDP 远程桌面会话已最小化或断开，无法采集画面 (BitBlt err=6)"),
            "rdp_suspended"
        );
        assert_eq!(
            classify_desktop_send_error("工作机处于锁屏或 UAC 安全桌面，无法采集画面"),
            "secure_desktop"
        );
        assert_eq!(
            classify_desktop_send_error("显示输出已改变或分辨率不支持"),
            "output_changed"
        );
        assert_eq!(
            classify_desktop_send_error("桌面采集失败 (BitBlt err=5)"),
            "bitblt_failed"
        );
        assert_eq!(classify_desktop_send_error("已停止显示"), "peer_closed");
        assert_eq!(classify_desktop_send_error("画面发送超时"), "timeout");
        assert_eq!(classify_desktop_send_error("画面请求已失效"), "auth_failed");
        assert_eq!(classify_desktop_send_error("协商失败"), "negotiation_failed");
    }
}
