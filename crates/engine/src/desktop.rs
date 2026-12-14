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
    pub(super) output: Option<DesktopOutput>,
    pub(super) allowed: bool,
    pub(super) status: Option<watch::Sender<DesktopStatus>>,
    generation: u64,
    stream: Option<tokio::task::JoinHandle<()>>,
}

impl Sender {
    pub(super) fn stop(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(task) = self.stream.take() {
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
    pub(super) fn desktop_status(&self) -> DesktopStatus {
        if !self.sender.capable {
            DesktopStatus::Unsupported
        } else if self.paused {
            DesktopStatus::Paused
        } else if !self.sender.output.as_ref().is_some_and(|o| {
            valid_screen(&self.local_screen) && self.local_screen.monitors[0] == o.monitor
        }) {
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

pub(super) fn valid_screen(screen: &ScreenInfo) -> bool {
    let [m] = screen.monitors.as_slice() else {
        return false;
    };
    m.is_primary
        && (2..=8192).contains(&m.width)
        && (2..=8192).contains(&m.height)
        && m.width * m.height <= 16_777_216
        && m.scale_factor.is_finite()
        && m.scale_factor > 0.0
        && m.x == screen.virtual_x
        && m.y == screen.virtual_y
        && m.width == screen.virtual_width
        && m.height == screen.virtual_height
        && m.x.checked_add(m.width).is_some()
        && m.y.checked_add(m.height).is_some()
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
        let output = allowed.then(crosslink_input::desktop_output).flatten();
        let result = {
            let mut g = self.inner.write();
            if g.role != DeviceRole::Client || !g.sender.capable || generation != g.grant_id {
                return Err("连接已变化，请重新核对主控".into());
            }
            g.sender.stop();
            g.sender.allowed = false;
            if allowed {
                g.sender.output = output;
            }
            let invalid = allowed && g.desktop_status() != DesktopStatus::NeedsConsent;
            g.sender.allowed = allowed && !invalid;
            let sent = g.report_desktop();
            if sent.is_err() {
                g.sender.allowed = false;
            }
            if invalid {
                Err("请确认仅启用一块显示器，并在更改后重新连接".into())
            } else {
                sent
            }
        };
        if !allowed {
            self.release_desktop_input();
        }
        self.emit_snapshot().await;
        result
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
        let mut g = self.inner.write();
        if !g
            .client_control_tx
            .as_ref()
            .is_some_and(|tx| tx.same_channel(source))
        {
            return;
        }
        g.sender.stop();
        let Some(key) = request else {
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
        let Some(output) = g.sender.output.clone() else {
            return;
        };
        let Some(host) = g.client_host_device_id.clone() else {
            return;
        };
        let addr = g.config.last_host_addr.clone();
        let engine = self.clone();
        let tx = source.clone();
        g.sender.stream = Some(tokio::spawn(async move {
            if engine.send_desktop(addr, host, output.clone(), key).await.is_err() {
                let changed = crosslink_input::desktop_output() != Some(output);
                if changed {
                    let mut g = engine.inner.write();
                    if g.sender.generation == generation
                        && g.client_control_tx
                            .as_ref()
                            .is_some_and(|s| s.same_channel(&tx))
                    {
                        g.sender.allowed = false;
                        g.sender.output = None;
                        if g.report_desktop().is_err() {
                            tracing::warn!("无法发送显示器变更状态");
                        }
                    }
                }
                engine.emit_snapshot().await;
            }
        }));
    }

    async fn send_desktop(
        &self,
        addr: String,
        host: String,
        output: DesktopOutput,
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
        // Prove that the encrypted video connection terminates at the same
        // endpoint as the control channel before sending any pixels.
        let proof = compute_auth_proof(&key, &conn.binding, "", b"desktop-sender");
        timeout(IO_LIMIT, conn.writer.send(&proof))
            .await
            .map_err(|_| "确认超时")?
            .map_err(|_| "发送确认失败")?;
        let response = timeout(IO_LIMIT, conn.reader.recv::<[u8; 32]>())
            .await
            .map_err(|_| "确认超时")?
            .map_err(|_| "确认失败")?;
        let expected = compute_auth_proof(&key, &conn.binding, "", b"desktop-receiver");
        verify_auth_proof(&expected, &response).map_err(|_| "画面请求已失效")?;

        if conn.desktop_v2_capable {
            self.send_desktop_v2(conn, output).await
        } else {
            self.send_desktop_v1(conn, output).await
        }
    }

    /// Full-duplex Desktop Stream v2: GPU/SW H.264 @ up to 60fps + 4:4:4 sharp still refresh
    /// + sliding-window pipelining (eliminates per-frame stop-and-wait RTT stall).
    async fn send_desktop_v2(
        &self,
        mut conn: HandshakedConnection,
        output: DesktopOutput,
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
        let v4_capable = conn.desktop_v4_capable;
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
        let max_bitrate = default_v2_bitrate(
            output.monitor.width.max(2) as u32,
            output.monitor.height.max(2) as u32,
            cap_cfg.max_width,
            cap_cfg.max_height,
        );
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
        let Ok(Ok(proof)) = timeout(IO_LIMIT, conn.reader.recv::<[u8; 32]>()).await else {
            return;
        };
        let key = {
            let mut g = self.inner.write();
            let Some(p) = g.peers.get(peer) else {
                return;
            };
            if !conn.desktop_capable || p.ip != conn.peer_addr.ip().to_string() {
                return;
            }
            let Some(view) = g.viewer.as_mut() else {
                return;
            };
            if view.peer != *peer || view.connected {
                return;
            }
            let expected = compute_auth_proof(&view.key, &conn.binding, "", b"desktop-sender");
            if verify_auth_proof(&expected, &proof).is_err() {
                return;
            }
            view.connected = true;
            view.key
        };
        let response = compute_auth_proof(&key, &conn.binding, "", b"desktop-receiver");
        if !matches!(timeout(IO_LIMIT, conn.writer.send(&response)).await, Ok(Ok(()))) {
            self.end_view(key);
            return;
        }

        if conn.desktop_v2_capable {
            self.receive_desktop_v2(conn, key).await;
        } else {
            self.receive_desktop_v1(conn, key).await;
        }
    }

    async fn receive_desktop_v2(&self, mut conn: HandshakedConnection, key: [u8; 32]) {
        let cfg = self.desktop_stream_config().await;
        if !matches!(timeout(IO_LIMIT, conn.writer.send(&cfg)).await, Ok(Ok(()))) {
            self.end_view(key);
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
            if let Some(view) = g.viewer.as_mut().filter(|v| v.key == key) {
                view.feedback_tx = Some(fb_tx.clone());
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

        loop {
            let Ok(Ok(packet)) = timeout(IO_LIMIT, reader.recv::<DesktopPacket>()).await else {
                break;
            };
            if !valid_packet(&packet) {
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
                    let Some(view) = g.viewer.as_mut().filter(|v| v.key == key) else {
                        return;
                    };
                    view.received = Instant::now();
                    true
                };
                if valid_view {
                    self.update_desktop_cursor_shape(shape);
                }
                continue;
            }
            let notify = {
                let mut g = self.inner.write();
                let Some(view) = g.viewer.as_mut().filter(|v| v.key == key) else {
                    return;
                };
                view.push_v2_packet(packet);
                Arc::clone(&view.frame_notify)
            };
            notify.notify_waiters();
        }
        self.end_view(key);
    }

    async fn receive_desktop_v1(&self, mut conn: HandshakedConnection, key: [u8; 32]) {
        loop {
            let Ok(Ok(frame)) = timeout(IO_LIMIT, conn.reader.recv::<DesktopFrame>()).await else {
                break;
            };
            if !valid_frame(&frame) {
                break;
            }
            let notify = {
                let mut g = self.inner.write();
                let Some(view) = g.viewer.as_mut().filter(|v| v.key == key) else {
                    return;
                };
                view.push_v1_frame(Arc::new(frame));
                Arc::clone(&view.frame_notify)
            };
            notify.notify_waiters();
            if !matches!(timeout(IO_LIMIT, conn.writer.send(&())).await, Ok(Ok(()))) {
                break;
            }
        }
        self.end_view(key);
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
}
