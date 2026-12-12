use super::*;
use crosslink_protocol::DesktopFrame;
use serde::Serialize;

#[cfg(test)]
#[path = "viewer_tests.rs"]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Waiting,
    Painted,
    Visible,
    Active,
}

#[derive(Serialize)]
pub struct ViewFrame {
    seq: u64,
    jpeg: String,
    cursor: Option<(f32, f32)>,
}

pub(super) struct Viewer {
    pub(super) peer: String,
    pub(super) key: [u8; 32],
    pub(super) connected: bool,
    pub(super) frame: Option<Arc<DesktopFrame>>,
    pub(super) received: Instant,
    pub(super) seq: u64,
    id: String,
    edge: Edge,
    rendered: u64,
    refreshed: Instant,
    started: Instant,
    phase: Phase,
    control: mpsc::Sender<ControlMessage>,
    stop: mpsc::OwnedPermit<ControlMessage>,
}

impl Viewer {
    fn new(peer: &str, edge: Edge, control: mpsc::Sender<ControlMessage>) -> Option<Self> {
        // Reserve stop capacity before starting, even if input saturates the queue.
        let stop = control.clone().try_reserve_owned().ok()?;
        Some(Self {
            stop,
            peer: peer.to_owned(),
            key: crosslink_net::crypto::random_nonce32(),
            connected: false,
            frame: None,
            received: Instant::now(),
            seq: 0,
            id: Uuid::new_v4().to_string(),
            edge,
            rendered: 0,
            refreshed: Instant::now(),
            started: Instant::now(),
            phase: Phase::Waiting,
            control,
        })
    }

    fn expired(&self) -> bool {
        if self.phase == Phase::Waiting {
            return self.started.elapsed() >= Duration::from_secs(5);
        }
        if self.phase != Phase::Active && self.started.elapsed() >= Duration::from_secs(5) {
            return true;
        }
        let limit = Duration::from_secs(2);
        self.received.elapsed() >= limit || self.refreshed.elapsed() >= limit
    }
}

impl RuntimeInner {
    pub(super) fn headless(&self, id: &str) -> bool {
        self.config.peer_profiles.get(id).is_some_and(|p| p.display_mode == DisplayMode::Headless)
    }

    pub(super) fn close_view(&mut self) {
        if let Some(v) = self.viewer.take() {
            v.stop.send(ControlMessage::DesktopStream(None));
        }
    }

    pub(super) fn cancel_pending(&mut self, edge: Option<Edge>) {
        if self.viewer.as_ref().is_some_and(|v| v.phase != Phase::Active && Some(v.edge) != edge) {
            self.close_view();
        }
    }
}

impl KvmEngine {
    pub(super) fn prepare_view(&self, g: &mut RuntimeInner, peer: &str, edge: Edge) -> bool {
        if g.viewer.as_ref().is_some_and(|v| v.peer != peer || v.edge != edge) {
            g.close_view();
        }
        if !g.headless(peer) { return true; }
        let Some(p) = g.peers.get(peer) else { return false };
        if p.desktop_status != DesktopStatus::Ready || p.inject_ready != Some(true)
            || !p.desktop_capable || p.identity.os != OsKind::Windows || !desktop::valid_screen(&p.screen)
        {
            g.close_view();
            return false;
        }
        if let Some(v) = g.viewer.as_mut() {
            if v.phase != Phase::Visible || v.expired() || !v.control.same_channel(&p.control_tx) {
                return false;
            }
            v.phase = Phase::Active;
            return true;
        }
        let Some(view) = Viewer::new(peer, edge, p.control_tx.clone()) else { return false };
        if view.control.try_send(ControlMessage::DesktopStream(Some(view.key))).is_err() {
            return false;
        }
        let id = view.id.clone();
        g.viewer = Some(view);
        self.emit_ui_action(UiActionEvent::OpenDesktop { id });
        false
    }

    pub fn next_desktop_frame(&self, id: &str, after: u64) -> Option<ViewFrame> {
        let (seq, frame) = {
            let g = self.inner.read();
            let view = g.viewer.as_ref().filter(|v| v.id == id && v.seq > after && !v.expired())?;
            (view.seq, view.frame.clone()?)
        };
        Some(ViewFrame {
            seq,
            jpeg: BASE64.encode(&frame.jpeg),
            cursor: frame.cursor,
        })
    }

    pub fn confirm_frame(&self, id: &str, seq: u64) -> bool {
        let mut g = self.inner.write();
        let Some(v) = g.viewer.as_mut().filter(|v| v.id == id) else { return false };
        if seq <= v.rendered || seq > v.seq || v.frame.is_none() || v.expired() {
            return false;
        }
        if v.phase == Phase::Waiting {
            v.phase = Phase::Painted;
        }
        v.rendered = seq;
        v.refreshed = Instant::now();
        true
    }

    pub fn viewer_active(&self, id: &str) -> Option<bool> {
        let g = self.inner.read();
        let v = g.viewer.as_ref().filter(|v| v.id == id && !v.expired())?;
        Some(v.phase != Phase::Waiting)
    }

    pub fn window_ready(&self, id: &str) -> bool {
        let mut g = self.inner.write();
        let Some(v) = g.viewer.as_mut().filter(|v| v.id == id) else { return false };
        if v.phase != Phase::Painted || v.expired() { return false; }
        v.phase = Phase::Visible;
        true
    }

    // The input router is independent of the WebView. A hung window must
    // never keep keyboard ownership, even if an IPC event was lost.
    pub(super) fn expire_view(&self) -> bool {
        let key = self.inner.read().viewer.as_ref().filter(|v| v.expired()).map(|v| v.key);
        if let Some(key) = key {
            self.end_view(key);
            return true;
        }
        false
    }

    pub fn dismiss_view(&self, id: &str) {
        let key = self.inner.read().viewer.as_ref().filter(|v| v.id == id).map(|v| v.key);
        if let Some(key) = key { self.end_view(key); }
    }

    pub(super) fn end_view(&self, key: [u8; 32]) {
        {
            let mut g = self.inner.write();
            if !g.viewer.as_ref().is_some_and(|v| v.key == key) { return; }
            self.recover_view(&mut g);
        }
        self.broadcast_topology_sync();
        self.emit_overlay(OverlayEffectEvent::HandoffToast {
            from_device: "无屏模式".into(),
            kind: "连接中断".into(),
            preview: "未收到工作机画面，键鼠已回到本机".into(),
        });
    }

    pub(super) fn recover_view(&self, g: &mut RuntimeInner) {
        let Some(v) = g.viewer.as_ref() else { return };
        g.blocked_edge = Some(v.edge);
        self.last_switch_ms.store(now_epoch_ms(), Ordering::Release);
        if v.phase == Phase::Active && matches!(&g.active_target, ActiveTarget::Remote {device_id, ..} if *device_id == v.peer) {
            self.bump_hot_version();
            self.remote_left_down.store(false, Ordering::Release);
            if v.control.try_send(ControlMessage::Leave).is_err() {
                tracing::warn!("工作机连接已中断或队列已满");
            }
            g.active_target = ActiveTarget::Local;
            Self::sync_udp_focus_locked(g);
            if let Some(cap) = &g.capture_handle {
                let (x, y) = reentry_coords(&g.local_screen, v.edge, 0.5);
                cap.exit_remote_mode(x, y);
            }
        }
        g.close_view();
    }

    pub(super) fn report_peer_status(self: &Arc<Self>, id: &str, status: DesktopStatus,
        source: &mpsc::Sender<ControlMessage>) {
        {
            let mut g = self.inner.write();
            let Some(p) = g.peers.get_mut(id) else { return };
            if !p.desktop_capable || !p.control_tx.same_channel(source) { return; }
            p.desktop_status = status;
            if status != DesktopStatus::Ready && g.viewer.as_ref().is_some_and(|v| v.peer == id) {
                self.recover_view(&mut g);
            }
        }
        let engine = self.clone();
        tokio::spawn(async move {
            engine.broadcast_topology_sync();
            engine.emit_snapshot().await;
        });
    }
}
