use super::*;
use crosslink_capture::{DesktopCaptureOutcome, DesktopCapturer};
use crosslink_input::DesktopOutput;
use crosslink_net::HandshakedConnection;
use crosslink_protocol::DesktopFrame;
use serde::Serialize;
use tokio::time::timeout;
use crosslink_net::crypto::{compute_auth_proof, verify_auth_proof};

const IO_LIMIT: Duration = Duration::from_secs(3);
const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(16);
const CURSOR_ONLY_INTERVAL: Duration = Duration::from_millis(33);
const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(500);
const INITIAL_JPEG_QUALITY: u8 = 76;
const MIN_JPEG_QUALITY: u8 = 56;
const MAX_JPEG_QUALITY: u8 = 78;

/// Wire-identical borrowed view of `DesktopFrame` so resending cached static frames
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
}

enum CaptureWorkerMsg {
    Outcome {
        outcome: DesktopCaptureOutcome,
        dxgi_active: bool,
    },
    Err(String),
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
        } else if !self.sender.output.as_ref().is_some_and(|o| valid_screen(&self.local_screen)
            && self.local_screen.monitors[0] == o.monitor) {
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
        self.sender.status.as_ref().ok_or("未连接主控")?
            .send(self.desktop_status()).map_err(|_| "主控状态通道已关闭".into())
    }
}

pub(super) fn valid_screen(screen: &ScreenInfo) -> bool {
    let [m] = screen.monitors.as_slice() else { return false };
    m.is_primary && (2..=8192).contains(&m.width) && (2..=8192).contains(&m.height)
        && m.width * m.height <= 16_777_216 && m.scale_factor.is_finite() && m.scale_factor > 0.0
        && m.x == screen.virtual_x && m.y == screen.virtual_y
        && m.width == screen.virtual_width && m.height == screen.virtual_height
        && m.x.checked_add(m.width).is_some() && m.y.checked_add(m.height).is_some()
}

impl KvmEngine {
    pub async fn allow_desktop(self: &Arc<Self>, allowed: bool, generation: String) -> Result<(), String> {
        let output = allowed.then(crosslink_input::desktop_output).flatten();
        let result = {
            let mut g = self.inner.write();
            if g.role != DeviceRole::Client || !g.sender.capable || generation != g.grant_id {
                return Err("连接已变化，请重新核对主控".into());
            }
            g.sender.stop();
            g.sender.allowed = false;
            if allowed { g.sender.output = output; }
            let invalid = allowed && g.desktop_status() != DesktopStatus::NeedsConsent;
            g.sender.allowed = allowed && !invalid;
            let sent = g.report_desktop();
            if sent.is_err() { g.sender.allowed = false; }
            if invalid {
                Err("请确认仅启用一块显示器，并在更改后重新连接".into())
            } else { sent }
        };
        if !allowed { self.release_desktop_input(); }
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

    pub(super) fn desktop_request(self: &Arc<Self>, source: &mpsc::Sender<ControlMessage>,
        request: Option<[u8; 32]>) {
        let mut g = self.inner.write();
        if !g.client_control_tx.as_ref().is_some_and(|tx| tx.same_channel(source)) {
            return;
        }
        g.sender.stop();
        let Some(key) = request else {
            let release = g.client_is_focused;
            g.client_is_focused = false;
            drop(g);
            if release { self.release_desktop_input(); }
            return;
        };
        let generation = g.sender.generation;
        if g.desktop_status() != DesktopStatus::Ready { return; }
        let Some(output) = g.sender.output.clone() else { return };
        let Some(host) = g.client_host_device_id.clone() else { return };
        let addr = g.config.last_host_addr.clone();
        let engine = self.clone();
        let tx = source.clone();
        g.sender.stream = Some(tokio::spawn(async move {
            if engine.send_desktop(addr, host, output.clone(), key).await.is_err() {
                let changed = crosslink_input::desktop_output() != Some(output);
                if changed {
                    let mut g = engine.inner.write();
                    if g.sender.generation == generation
                        && g.client_control_tx.as_ref().is_some_and(|s| s.same_channel(&tx))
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

    async fn send_desktop(&self, addr: String, host: String, output: DesktopOutput,
        key: [u8; 32]) -> Result<(), String> {
        let (identity, screen, pin) = self.local_identity();
        let connect = connect_handshake(&addr, ChannelKind::Desktop, identity, screen, &pin);
        let mut conn = timeout(IO_LIMIT, connect).await.map_err(|_| "画面通道超时")?
            .map_err(|_| "画面握手失败")?;
        if !conn.desktop_capable || conn.peer_identity.device_id != host {
            return Err("主控不匹配".into());
        }
        // Prove that the encrypted video connection terminates at the same
        // endpoint as the control channel before sending any pixels.
        let proof = compute_auth_proof(&key, &conn.binding, "", b"desktop-sender");
        timeout(IO_LIMIT, conn.writer.send(&proof)).await
            .map_err(|_| "确认超时")?.map_err(|_| "发送确认失败")?;
        let response = timeout(IO_LIMIT, conn.reader.recv::<[u8; 32]>()).await
            .map_err(|_| "确认超时")?.map_err(|_| "确认失败")?;
        let expected = compute_auth_proof(&key, &conn.binding, "", b"desktop-receiver");
        verify_auth_proof(&expected, &response).map_err(|_| "画面请求已失效")?;

        // Spawn one persistent capture worker thread so DXGI Desktop Duplication, WIC SIMD
        // encoder, and GDI DIBSection stay warm across frames with zero per-frame allocs.
        let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<CaptureReq>(1);
        let (res_tx, mut res_rx) = tokio::sync::mpsc::channel::<CaptureWorkerMsg>(1);
        let worker_output = output.clone();
        std::thread::Builder::new()
            .name("crosslink-desktop-cap".into())
            .spawn(move || {
                let mut capturer = match DesktopCapturer::new(worker_output) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = res_tx.blocking_send(CaptureWorkerMsg::Err(e.to_string()));
                        return;
                    }
                };
                while let Ok(req) = req_rx.recv() {
                    let msg = match capturer.capture_next(req.wait_ms, req.quality) {
                        Ok(outcome) => CaptureWorkerMsg::Outcome {
                            outcome,
                            dxgi_active: capturer.is_dxgi_active(),
                        },
                        Err(e) => CaptureWorkerMsg::Err(e.to_string()),
                    };
                    if res_tx.blocking_send(msg).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| "无法启动桌面采集线程")?;

        let mut cached: Option<(u32, u32, Vec<u8>)> = None;
        let mut last_cursor: Option<(f32, f32)> = None;
        let mut last_send = Instant::now() - KEEPALIVE_INTERVAL;
        let mut quality: u8 = INITIAL_JPEG_QUALITY;
        let mut ewma_net_ms: f64 = 5.0;

        loop {
            let cycle_start = Instant::now();
            let wait_ms = if cached.is_none() { 16 } else { 12 };
            if req_tx.send(CaptureReq { wait_ms, quality }).is_err() {
                return Err("采集线程已退出".into());
            }
            let Some(worker_msg) = res_rx.recv().await else {
                return Err("采集任务中断".into());
            };
            let (outcome, dxgi_active) = match worker_msg {
                CaptureWorkerMsg::Outcome {
                    outcome,
                    dxgi_active,
                } => (outcome, dxgi_active),
                CaptureWorkerMsg::Err(e) => return Err(e),
            };

            let cursor = sample_cursor(&output);
            let mut should_send = false;
            match outcome {
                DesktopCaptureOutcome::Frame(frame) => {
                    tracing::trace!(
                        target: "crosslink_count",
                        frames_encoded = 1u64,
                        encode_us = cycle_start.elapsed().as_micros() as u64
                    );
                    cached = Some((frame.width, frame.height, frame.jpeg_bytes));
                    should_send = true;
                }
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
                // Cap active stream to ~60 FPS without quantizing slow frames to fixed tick multiples.
                let elapsed = cycle_start.elapsed();
                if elapsed < MIN_FRAME_INTERVAL {
                    tokio::time::sleep(MIN_FRAME_INTERVAL - elapsed).await;
                }
            } else if !dxgi_active {
                // On GDI fallback (no DXGI wait), yield briefly when desktop is completely static.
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
        let Ok(Ok(proof)) = timeout(IO_LIMIT, conn.reader.recv::<[u8; 32]>()).await else { return };
        let key = {
            let mut g = self.inner.write();
            let Some(p) = g.peers.get(peer) else { return };
            if !conn.desktop_capable || p.ip != conn.peer_addr.ip().to_string() { return; }
            let Some(view) = g.viewer.as_mut() else { return };
            if view.peer != *peer || view.connected { return; }
            let expected = compute_auth_proof(&view.key, &conn.binding, "", b"desktop-sender");
            if verify_auth_proof(&expected, &proof).is_err() { return; }
            view.connected = true;
            view.key
        };
        let response = compute_auth_proof(&key, &conn.binding, "", b"desktop-receiver");
        if !matches!(timeout(IO_LIMIT, conn.writer.send(&response)).await, Ok(Ok(()))) {
            self.end_view(key);
            return;
        }
        loop {
            let Ok(Ok(frame)) = timeout(IO_LIMIT, conn.reader.recv::<DesktopFrame>()).await else { break };
            if !valid_frame(&frame) { break; }
            let notify = {
                let mut g = self.inner.write();
                let Some(view) = g.viewer.as_mut().filter(|v| v.key == key) else { return };
                view.seq += 1;
                view.frame = Some(Arc::new(frame));
                view.received = Instant::now();
                Arc::clone(&view.frame_notify)
            };
            notify.notify_waiters();
            if !matches!(timeout(IO_LIMIT, conn.writer.send(&())).await, Ok(Ok(()))) { break; }
        }
        self.end_view(key);
    }
}

fn sample_cursor(output: &DesktopOutput) -> Option<(f32, f32)> {
    let (x, y) = get_cursor_position();
    let m = &output.monitor;
    let cursor = (
        x.saturating_sub(m.x) as f32 / m.width as f32,
        y.saturating_sub(m.y) as f32 / m.height as f32,
    );
    Some(cursor).filter(in_bounds)
}

fn adapt_quality(current: u8, ewma_net_ms: f64) -> u8 {
    if ewma_net_ms > 28.0 {
        current.saturating_sub(4).max(MIN_JPEG_QUALITY)
    } else if ewma_net_ms > 16.0 {
        current.saturating_sub(2).max(64)
    } else if ewma_net_ms < 9.0 {
        (current + 1).min(MAX_JPEG_QUALITY)
    } else {
        current
    }
}

fn in_bounds(&(x, y): &(f32, f32)) -> bool {
    (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)
}

pub(super) fn valid_frame(frame: &DesktopFrame) -> bool {
    if !(1..=1920).contains(&frame.width) || !(1..=8192).contains(&frame.height)
        || frame.width * frame.height > 8_388_608 || frame.jpeg.len() > 8 * 1024 * 1024
        || frame.cursor.as_ref().is_some_and(|xy| !in_bounds(xy)) {
        return false;
    }
    image::ImageReader::with_format(std::io::Cursor::new(&frame.jpeg), image::ImageFormat::Jpeg)
        .into_dimensions().ok() == Some((frame.width, frame.height))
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
}
