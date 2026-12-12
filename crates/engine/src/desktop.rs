use super::*;
use crosslink_input::DesktopOutput;
use crosslink_net::HandshakedConnection;
use crosslink_protocol::DesktopFrame;
use tokio::time::timeout;
use crosslink_net::crypto::{compute_auth_proof, verify_auth_proof};

const IO_LIMIT: Duration = Duration::from_secs(3);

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
        let mut clock = tokio::time::interval(Duration::from_millis(33));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            clock.tick().await;
            let selected = output.clone();
            let frame = tokio::task::spawn_blocking(move || capture_frame(&selected))
                .await.map_err(|_| "采集任务异常")??;
            timeout(IO_LIMIT, conn.writer.send(&frame)).await
                .map_err(|_| "画面发送超时")?.map_err(|_| "画面中断")?;
            timeout(IO_LIMIT, conn.reader.recv::<()>()).await
                .map_err(|_| "帧确认超时")?.map_err(|_| "已停止显示")?;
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
            {
                let mut g = self.inner.write();
                let Some(view) = g.viewer.as_mut().filter(|v| v.key == key) else { return };
                view.seq += 1;
                view.frame = Some(Arc::new(frame));
                view.received = Instant::now();
            }
            if !matches!(timeout(IO_LIMIT, conn.writer.send(&())).await, Ok(Ok(()))) { break; }
        }
        self.end_view(key);
    }
}

fn capture_frame(output: &DesktopOutput) -> Result<DesktopFrame, String> {
    let frame = crosslink_capture::capture_desktop(output).map_err(|e| e.to_string())?;
    let (x, y) = get_cursor_position();
    let m = &output.monitor;
    let cursor = (
        x.saturating_sub(m.x) as f32 / m.width as f32,
        y.saturating_sub(m.y) as f32 / m.height as f32,
    );
    Ok(DesktopFrame {
        width: frame.width,
        height: frame.height,
        cursor: Some(cursor).filter(in_bounds),
        jpeg: frame.jpeg_bytes,
    })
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
