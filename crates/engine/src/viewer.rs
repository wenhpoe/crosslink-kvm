use super::*;
use crosslink_protocol::{
    DesktopCursorShape, DesktopFeedback, DesktopFrame, DesktopPacket, DesktopStreamConfig,
};
use serde::Serialize;
use tokio::sync::Notify;

#[cfg(test)]
#[path = "viewer_tests.rs"]
mod tests;

const CURSOR_UNSET: u64 = u64::MAX;
const MAX_VIEWER_QUEUE: usize = 12;

#[derive(Clone)]
pub enum ViewerPacketKind {
    H264 {
        width: u32,
        height: u32,
        timestamp_us: u64,
        is_keyframe: bool,
        data: Arc<[u8]>,
    },
    Jpeg {
        width: u32,
        height: u32,
        is_still_refresh: bool,
        data: Arc<[u8]>,
    },
    Patch {
        frame_w: u32,
        frame_h: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        is_png: bool,
        data: Arc<[u8]>,
    },
    Heartbeat,
}

#[derive(Clone)]
pub struct ViewerPacket {
    pub seq: u64,
    pub cursor: Option<(f32, f32)>,
    pub kind: ViewerPacketKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DesktopCursorUpdate {
    pub seq: u32,
    pub x: f32,
    pub y: f32,
    pub native_cursor: bool,
    pub shape: DesktopCursorShape,
}

#[inline]
fn pack_cursor(x: f32, y: f32) -> u64 {
    (x.to_bits() as u64) | ((y.to_bits() as u64) << 32)
}

#[inline]
fn unpack_cursor(packed: u64) -> Option<(f32, f32)> {
    if packed == CURSOR_UNSET {
        return None;
    }
    let x = f32::from_bits(packed as u32);
    let y = f32::from_bits((packed >> 32) as u32);
    if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
        Some((x, y))
    } else {
        None
    }
}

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

pub(super) fn sorted_monitors(screen: &ScreenInfo) -> Vec<MonitorRect> {
    if screen.monitors.is_empty() {
        return vec![MonitorRect {
            x: screen.virtual_x,
            y: screen.virtual_y,
            width: screen.virtual_width.max(2),
            height: screen.virtual_height.max(2),
            scale_factor: 1.0,
            is_primary: true,
        }];
    }
    let mut mons = screen.monitors.clone();
    mons.sort_by_key(|m| (m.x, m.y, !m.is_primary));
    mons
}

/// Select the single Host monitor that shares display space with a single-screen headless peer.
///
/// Matches the crossing edge so a multi-monitor Host shares its leftmost monitor when the
/// headless PC is placed on the left, its rightmost monitor when placed on the right, and
/// likewise for top/bottom (breaking ties using the crossing cursor coordinate, then primary).
pub(super) fn select_single_host_monitor(
    host_mons: &[MonitorRect],
    edge: Edge,
    cursor_pos: Option<(i32, i32)>,
) -> MonitorRect {
    if host_mons.len() <= 1 {
        return host_mons[0].clone();
    }
    let candidates: Vec<&MonitorRect> = match edge {
        Edge::Left => {
            let min_x = host_mons.iter().map(|m| m.x).min().unwrap_or(0);
            host_mons.iter().filter(|m| m.x == min_x).collect()
        }
        Edge::Right => {
            let max_x = host_mons
                .iter()
                .map(|m| m.x.saturating_add(m.width))
                .max()
                .unwrap_or(0);
            host_mons
                .iter()
                .filter(|m| m.x.saturating_add(m.width) == max_x)
                .collect()
        }
        Edge::Top => {
            let min_y = host_mons.iter().map(|m| m.y).min().unwrap_or(0);
            host_mons.iter().filter(|m| m.y == min_y).collect()
        }
        Edge::Bottom => {
            let max_y = host_mons
                .iter()
                .map(|m| m.y.saturating_add(m.height))
                .max()
                .unwrap_or(0);
            host_mons
                .iter()
                .filter(|m| m.y.saturating_add(m.height) == max_y)
                .collect()
        }
    };
    let pool: Vec<&MonitorRect> = if candidates.is_empty() {
        host_mons.iter().collect()
    } else {
        candidates
    };
    if pool.len() == 1 {
        return pool[0].clone();
    }
    if let Some((cx, cy)) = cursor_pos {
        if let Some(best) = pool.iter().min_by_key(|m| {
            let right = m.x.saturating_add(m.width.max(1)) - 1;
            let bottom = m.y.saturating_add(m.height.max(1)) - 1;
            let px = cx.clamp(m.x, right);
            let py = cy.clamp(m.y, bottom);
            let dx = (cx - px) as i64;
            let dy = (cy - py) as i64;
            (dx * dx + dy * dy, !m.is_primary)
        }) {
            return (*best).clone();
        }
    }
    pool.iter()
        .find(|m| m.is_primary)
        .copied()
        .unwrap_or(pool[0])
        .clone()
}

pub(super) struct ViewerDisplay {
    pub(super) host_monitor: MonitorRect,
    pub(super) remote_monitor: MonitorRect,
    pub(super) connected: bool,
    pub(super) frame: Option<Arc<DesktopFrame>>,
    pub(super) queue: VecDeque<ViewerPacket>,
    pub(super) has_visual_frame: bool,
    pub(super) awaiting_keyframe: bool,
    pub(super) feedback_tx: Option<mpsc::Sender<DesktopFeedback>>,
    pub(super) received: Instant,
    pub(super) refreshed: Instant,
    pub(super) seq: u64,
    pub(super) rendered: u64,
    pub(super) painted: bool,
    pub(super) frame_notify: Arc<Notify>,
}

impl ViewerDisplay {
    fn new(host_monitor: MonitorRect, remote_monitor: MonitorRect) -> Self {
        let now = Instant::now();
        Self {
            host_monitor,
            remote_monitor,
            connected: false,
            frame: None,
            queue: VecDeque::with_capacity(MAX_VIEWER_QUEUE),
            has_visual_frame: false,
            awaiting_keyframe: false,
            feedback_tx: None,
            received: now,
            refreshed: now,
            seq: 0,
            rendered: 0,
            painted: false,
            frame_notify: Arc::new(Notify::new()),
        }
    }

    pub(super) fn push_v1_frame(&mut self, frame: Arc<DesktopFrame>) {
        self.seq += 1;
        self.received = Instant::now();
        self.has_visual_frame = true;
        let pkt = ViewerPacket {
            seq: self.seq,
            cursor: frame.cursor,
            kind: ViewerPacketKind::Jpeg {
                width: frame.width,
                height: frame.height,
                is_still_refresh: false,
                data: Arc::from(frame.jpeg.as_slice()),
            },
        };
        self.frame = Some(frame);
        self.queue.clear();
        self.queue.push_back(pkt);
    }

    pub(super) fn push_v2_packet(&mut self, pkt: DesktopPacket) {
        self.seq += 1;
        self.received = Instant::now();
        match pkt {
            DesktopPacket::H264 {
                width,
                height,
                timestamp_us,
                is_keyframe,
                cursor,
                data,
                ..
            } => {
                self.has_visual_frame = true;
                if is_keyframe {
                    // A fresh IDR starts a clean dependency chain — drop stale backlog immediately.
                    self.queue.clear();
                    self.awaiting_keyframe = false;
                } else if self.awaiting_keyframe {
                    return;
                } else if self.queue.len() >= MAX_VIEWER_QUEUE {
                    // Viewer fell behind: drop backlog and request an immediate IDR so decoder never corrupts.
                    self.queue.clear();
                    self.awaiting_keyframe = true;
                    if let Some(tx) = self.feedback_tx.as_ref() {
                        let _ = tx.try_send(DesktopFeedback::RequestKeyFrame);
                    }
                    return;
                }
                self.queue.push_back(ViewerPacket {
                    seq: self.seq,
                    cursor,
                    kind: ViewerPacketKind::H264 {
                        width,
                        height,
                        timestamp_us,
                        is_keyframe,
                        data: Arc::from(data),
                    },
                });
            }
            DesktopPacket::Jpeg {
                width,
                height,
                is_still_refresh,
                cursor,
                data,
                ..
            } => {
                self.has_visual_frame = true;
                if !is_still_refresh {
                    self.frame = Some(Arc::new(DesktopFrame {
                        width,
                        height,
                        cursor,
                        jpeg: data.clone(),
                    }));
                    self.queue.retain(|p| !matches!(p.kind, ViewerPacketKind::Jpeg { is_still_refresh: false, .. }));
                } else {
                    self.queue.retain(|p| !matches!(p.kind, ViewerPacketKind::Jpeg { is_still_refresh: true, .. }));
                }
                if self.queue.len() >= MAX_VIEWER_QUEUE {
                    if !is_still_refresh {
                        self.queue.clear();
                    } else {
                        return;
                    }
                }
                self.queue.push_back(ViewerPacket {
                    seq: self.seq,
                    cursor,
                    kind: ViewerPacketKind::Jpeg {
                        width,
                        height,
                        is_still_refresh,
                        data: Arc::from(data),
                    },
                });
            }
            DesktopPacket::Heartbeat { cursor, .. } => {
                if let Some(last) = self.queue.back_mut() {
                    if matches!(last.kind, ViewerPacketKind::Heartbeat) {
                        last.seq = self.seq;
                        last.cursor = cursor;
                        return;
                    }
                }
                if self.queue.len() < MAX_VIEWER_QUEUE {
                    self.queue.push_back(ViewerPacket {
                        seq: self.seq,
                        cursor,
                        kind: ViewerPacketKind::Heartbeat,
                    });
                }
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
                self.has_visual_frame = true;
                let is_fullscreen = x == 0 && y == 0 && width == frame_w && height == frame_h;
                if is_fullscreen {
                    // Full-screen original frame supersedes any earlier queued patches/frames.
                    self.queue.clear();
                } else if self.queue.len() >= MAX_VIEWER_QUEUE {
                    // Never drop partial dirty rects out of order; ask sender for a fresh keyframe.
                    self.queue.clear();
                    self.awaiting_keyframe = true;
                    if let Some(tx) = self.feedback_tx.as_ref() {
                        let _ = tx.try_send(DesktopFeedback::RequestKeyFrame);
                    }
                    return;
                }
                self.queue.push_back(ViewerPacket {
                    seq: self.seq,
                    cursor,
                    kind: ViewerPacketKind::Patch {
                        frame_w,
                        frame_h,
                        x,
                        y,
                        width,
                        height,
                        is_png,
                        data: Arc::from(data),
                    },
                });
            }
            DesktopPacket::CursorShape { .. } => {}
        }
    }

    pub(super) fn request_keyframe_locked(&mut self) {
        self.queue.clear();
        self.awaiting_keyframe = true;
        if let Some(tx) = self.feedback_tx.as_ref() {
            let _ = tx.try_send(DesktopFeedback::RequestKeyFrame);
        }
    }
}

pub(super) struct Viewer {
    pub(super) peer: String,
    pub(super) key: [u8; 32],
    pub(super) displays: Vec<ViewerDisplay>,
    pub(super) state_notify: Arc<Notify>,
    active_flag: Arc<AtomicBool>,
    pending_flag: Arc<AtomicBool>,
    native_cursor_flag: Arc<AtomicBool>,
    id: String,
    edge: Edge,
    entry_cursor: Option<(i32, i32)>,
    started: Instant,
    phase: Phase,
    control: mpsc::Sender<ControlMessage>,
    stop: Option<mpsc::OwnedPermit<ControlMessage>>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.active_flag.store(false, Ordering::Release);
        self.pending_flag.store(false, Ordering::Release);
        self.native_cursor_flag.store(false, Ordering::Release);
        for d in &self.displays {
            d.frame_notify.notify_waiters();
        }
        self.state_notify.notify_waiters();
    }
}

impl Viewer {
    fn new(
        peer: &str,
        edge: Edge,
        entry_cursor: Option<(i32, i32)>,
        control: mpsc::Sender<ControlMessage>,
        pairs: Vec<(MonitorRect, MonitorRect)>,
        active_flag: Arc<AtomicBool>,
        pending_flag: Arc<AtomicBool>,
        native_cursor_flag: Arc<AtomicBool>,
    ) -> Option<Self> {
        if pairs.is_empty() {
            return None;
        }
        // Reserve stop capacity before starting, even if input saturates the queue.
        let stop = control.clone().try_reserve_owned().ok()?;
        active_flag.store(false, Ordering::Release);
        pending_flag.store(true, Ordering::Release);
        native_cursor_flag.store(false, Ordering::Release);
        let displays = pairs
            .into_iter()
            .map(|(hm, rm)| ViewerDisplay::new(hm, rm))
            .collect();
        Some(Self {
            stop: Some(stop),
            peer: peer.to_owned(),
            key: crosslink_net::crypto::random_nonce32(),
            displays,
            state_notify: Arc::new(Notify::new()),
            active_flag,
            pending_flag,
            native_cursor_flag,
            id: Uuid::new_v4().to_string(),
            edge,
            entry_cursor,
            started: Instant::now(),
            phase: Phase::Waiting,
            control,
        })
    }

    fn needs_multi_fallback(&self) -> bool {
        self.displays.len() > 1
            && self.phase == Phase::Waiting
            && self.displays[0].painted
            && !self.displays.iter().all(|d| d.painted)
            && self.started.elapsed() >= Duration::from_millis(2500)
    }

    fn expired(&self) -> bool {
        if self.phase == Phase::Waiting {
            return self.started.elapsed() >= Duration::from_secs(5);
        }
        if self.phase != Phase::Active && self.started.elapsed() >= Duration::from_secs(5) {
            return true;
        }
        let limit = Duration::from_secs(2);
        self.displays
            .iter()
            .any(|d| d.received.elapsed() >= limit || d.refreshed.elapsed() >= limit)
    }

    pub(super) fn paired_monitors(&self) -> Vec<(MonitorRect, MonitorRect)> {
        self.displays
            .iter()
            .map(|d| (d.host_monitor.clone(), d.remote_monitor.clone()))
            .collect()
    }
}

impl RuntimeInner {
    pub(super) fn headless(&self, id: &str) -> bool {
        self.config.peer_profiles.get(id).is_some_and(|p| p.display_mode == DisplayMode::Headless)
    }

    pub(super) fn close_view(&mut self) {
        if let Some(mut v) = self.viewer.take() {
            if let Some(stop) = v.stop.take() {
                stop.send(ControlMessage::DesktopStream(None));
            }
        }
    }

    pub(super) fn cancel_pending(&mut self, edge: Option<Edge>) {
        if self.viewer.as_ref().is_some_and(|v| v.phase != Phase::Active && Some(v.edge) != edge) {
            self.close_view();
        }
    }
}

impl KvmEngine {
    pub(super) fn diagnose_headless_block(
        g: &RuntimeInner,
        peer: &str,
    ) -> (&'static str, &'static str, Option<DesktopStatus>, usize, usize, bool) {
        let host_monitors = g.local_screen.monitors.len();
        let Some(p) = g.peers.get(peer) else {
            return (
                "设备未连接",
                "目标工作机已断开连接，请确认两台设备已连接后重试",
                None,
                host_monitors,
                0,
                false,
            );
        };
        let peer_monitors = p.screen.monitors.len();
        let screen_ok = desktop::valid_screen(&p.screen);
        let (kind, preview) = if !p.desktop_capable {
            (
                "版本需更新",
                "工作机版本不支持无屏模式，请更新两台设备到最新版本",
            )
        } else if p.identity.os != OsKind::Windows {
            (
                "暂不支持",
                "无屏桌面模式目前仅支持 Windows 被控工作机",
            )
        } else if p.inject_ready != Some(true) {
            (
                "缺少输入权限",
                "工作机缺少输入控制权限，请先在工作机完成授权",
            )
        } else {
            match p.desktop_status {
                DesktopStatus::NoDisplay => (
                    "未检测到显示输出",
                    "无屏工作机当前无可用显示器，请在工作机启用 Virtual Display Driver 虚拟显示器（支持 1–4 块扩展屏）",
                ),
                DesktopStatus::NeedsConsent => (
                    "等待工作机授权",
                    "请在工作机点击「允许本次桌面共享」，或开启「重启自动授权」",
                ),
                DesktopStatus::Paused => (
                    "工作机已暂停",
                    "工作机当前已暂停共享，请在工作机恢复后再试",
                ),
                DesktopStatus::Unsupported => (
                    "版本需更新",
                    "工作机当前版本不支持无屏模式，请更新后重试",
                ),
                DesktopStatus::Ready if !screen_ok => (
                    "显示参数异常",
                    "工作机显示器布局参数异常，请重新连接或在工作机刷新显示设置",
                ),
                DesktopStatus::Ready => (
                    "画面通道忙碌",
                    "工作机控制通道繁忙，请稍候再次移入",
                ),
            }
        };
        (
            kind,
            preview,
            Some(p.desktop_status),
            host_monitors,
            peer_monitors,
            screen_ok,
        )
    }

    #[cfg(test)]
    pub(super) fn prepare_view(&self, g: &mut RuntimeInner, peer: &str, edge: Edge) -> bool {
        self.prepare_view_at(g, peer, edge, None)
    }

    pub(super) fn prepare_view_at(
        &self,
        g: &mut RuntimeInner,
        peer: &str,
        edge: Edge,
        entry_cursor: Option<(i32, i32)>,
    ) -> bool {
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
            v.pending_flag.store(false, Ordering::Release);
            v.active_flag.store(true, Ordering::Release);
            return true;
        }
        let allow_multi = !g
            .desktop_multi_fallback_until
            .get(peer)
            .is_some_and(|until| Instant::now() < *until);
        let _ = self.start_viewer_locked(g, peer, edge, entry_cursor, allow_multi);
        false
    }

    fn start_viewer_locked(
        &self,
        g: &mut RuntimeInner,
        peer: &str,
        edge: Edge,
        entry_cursor: Option<(i32, i32)>,
        allow_multi: bool,
    ) -> bool {
        let Some(p) = g.peers.get(peer) else {
            return false;
        };
        if p.desktop_status != DesktopStatus::Ready
            || p.inject_ready != Some(true)
            || !p.desktop_capable
            || p.identity.os != OsKind::Windows
            || !desktop::valid_screen(&p.screen)
        {
            return false;
        }
        let host_mons = sorted_monitors(&g.local_screen);
        let peer_mons = sorted_monitors(&p.screen);
        let multi_count = if allow_multi
            && p.desktop_v5_capable
            && host_mons.len() > 1
            && peer_mons.len() > 1
        {
            host_mons
                .len()
                .min(peer_mons.len())
                .min(desktop::MAX_HEADLESS_DISPLAYS)
        } else {
            1
        };
        let pairs: Vec<(MonitorRect, MonitorRect)> = if multi_count > 1 {
            host_mons
                .into_iter()
                .zip(peer_mons)
                .take(multi_count)
                .collect()
        } else {
            let hm = select_single_host_monitor(&host_mons, edge, entry_cursor);
            let rm = peer_mons
                .iter()
                .find(|m| m.is_primary)
                .cloned()
                .unwrap_or_else(|| peer_mons[0].clone());
            vec![(hm, rm)]
        };
        let host_monitors: Vec<MonitorRect> = pairs.iter().map(|(h, _)| h.clone()).collect();
        let Some(view) = Viewer::new(
            peer,
            edge,
            entry_cursor,
            p.control_tx.clone(),
            pairs,
            Arc::clone(&self.desktop_viewer_active),
            Arc::clone(&self.desktop_viewer_pending),
            Arc::clone(&self.desktop_native_cursor),
        ) else {
            return false;
        };
        let start_msg = if multi_count > 1 {
            ControlMessage::DesktopStreamMulti {
                key: view.key,
                count: multi_count as u8,
            }
        } else {
            ControlMessage::DesktopStream(Some(view.key))
        };
        if view.control.try_send(start_msg).is_err() {
            return false;
        }
        self.desktop_cursor_packed.store(CURSOR_UNSET, Ordering::Release);
        self.desktop_cursor_ms.store(0, Ordering::Release);
        *self.desktop_cursor_shape.write() = DesktopCursorShape::Default;
        self.desktop_cursor_shape_seq.store(1, Ordering::Release);
        let id = view.id.clone();
        g.viewer = Some(view);
        self.viewer_session_notify.notify_waiters();
        self.emit_ui_action(UiActionEvent::OpenDesktop {
            id,
            monitors: host_monitors,
        });
        true
    }

    pub fn local_monitor_count(&self) -> usize {
        self.inner
            .read()
            .local_screen
            .monitors
            .len()
            .clamp(1, desktop::MAX_HEADLESS_DISPLAYS)
    }

    pub fn has_headless_peer(&self) -> bool {
        self.inner
            .read()
            .config
            .peer_profiles
            .values()
            .any(|p| p.display_mode == DisplayMode::Headless)
    }

    pub fn current_viewer_id(&self) -> Option<String> {
        let g = self.inner.read();
        g.viewer
            .as_ref()
            .filter(|v| !v.expired())
            .map(|v| v.id.clone())
    }

    pub fn dismiss_active_view(&self) {
        let key = self.inner.read().viewer.as_ref().map(|v| v.key);
        if let Some(key) = key {
            self.end_view(key);
        }
    }

    pub(super) fn update_desktop_cursor(&self, norm_x: f32, norm_y: f32) {
        if !self.desktop_viewer_active.load(Ordering::Relaxed) {
            return;
        }
        let nx = norm_x.clamp(0.0, 1.0);
        let ny = norm_y.clamp(0.0, 1.0);
        self.desktop_cursor_packed
            .store(pack_cursor(nx, ny), Ordering::Release);
        self.desktop_cursor_ms
            .store(now_epoch_ms(), Ordering::Release);
        self.desktop_cursor_seq.fetch_add(1, Ordering::Release);
        if !self.desktop_native_cursor.load(Ordering::Relaxed) {
            self.desktop_cursor_notify.notify_waiters();
        }
    }

    pub(super) fn update_desktop_cursor_shape(&self, shape: DesktopCursorShape) {
        {
            let mut guard = self.desktop_cursor_shape.write();
            if *guard == shape {
                return;
            }
            *guard = shape;
        }
        let next_shape = self.desktop_cursor_shape_seq.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if next_shape == 0 {
            self.desktop_cursor_shape_seq.store(1, Ordering::Release);
        }
        self.desktop_cursor_seq.fetch_add(1, Ordering::Release);
        self.desktop_cursor_notify.notify_waiters();
    }

    pub fn set_desktop_viewer_caps(
        &self,
        supports_h264: bool,
        max_width: u32,
        max_height: u32,
        target_fps: u8,
    ) {
        self.set_desktop_viewer_caps_for(0, supports_h264, max_width, max_height, target_fps);
    }

    pub fn set_desktop_viewer_caps_for(
        &self,
        display_index: usize,
        supports_h264: bool,
        max_width: u32,
        max_height: u32,
        target_fps: u8,
    ) {
        let cfg = DesktopStreamConfig {
            supports_h264,
            max_width: max_width.clamp(640, 3840),
            max_height: max_height.clamp(480, 2160),
            target_fps: target_fps.clamp(15, 120),
        };
        self.desktop_viewer_caps.write().insert(display_index, cfg);
        self.desktop_caps_reported.store(true, Ordering::Release);
        self.desktop_caps_notify.notify_waiters();
    }

    pub(super) async fn desktop_stream_config_for(&self, display_index: usize) -> DesktopStreamConfig {
        let has_exact = || self.desktop_viewer_caps.read().contains_key(&display_index);
        if !has_exact() {
            let notified = self.desktop_caps_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !has_exact() {
                let _ = tokio::time::timeout(Duration::from_millis(120), notified).await;
            }
        }
        let guard = self.desktop_viewer_caps.read();
        if let Some(cfg) = guard.get(&display_index) {
            return cfg.clone();
        }
        if let Some(cfg) = guard.get(&0) {
            return cfg.clone();
        }
        DesktopStreamConfig {
            supports_h264: true,
            max_width: 3840,
            max_height: 2160,
            target_fps: 60,
        }
    }

    pub async fn wait_desktop_session(&self, after_id: &str) -> Option<String> {
        self.wait_desktop_session_for(after_id, 0).await
    }

    pub async fn wait_desktop_session_for(
        &self,
        after_id: &str,
        display_index: usize,
    ) -> Option<String> {
        loop {
            if self.closing.load(Ordering::Acquire) {
                return None;
            }
            {
                let g = self.inner.read();
                if let Some(v) = g
                    .viewer
                    .as_ref()
                    .filter(|v| !v.expired() && v.id != after_id && v.displays.len() > display_index)
                {
                    return Some(v.id.clone());
                }
            }
            let notified = self.viewer_session_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let g = self.inner.read();
                if let Some(v) = g
                    .viewer
                    .as_ref()
                    .filter(|v| !v.expired() && v.id != after_id && v.displays.len() > display_index)
                {
                    return Some(v.id.clone());
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(500), notified).await;
        }
    }

    /// Event-driven zero-polling wait for the next desktop stream packet (H.264 / sharp JPEG / Heartbeat).
    /// Confirms `rendered` (when > 0) inline and optionally requests an immediate IDR keyframe.
    pub async fn wait_desktop_packet(
        &self,
        id: &str,
        after: u64,
        rendered: u64,
        request_keyframe: bool,
    ) -> Result<ViewerPacket, ()> {
        self.wait_desktop_packet_for(id, 0, after, rendered, request_keyframe)
            .await
    }

    pub async fn wait_desktop_packet_for(
        &self,
        id: &str,
        display_index: usize,
        after: u64,
        rendered: u64,
        request_keyframe: bool,
    ) -> Result<ViewerPacket, ()> {
        if request_keyframe {
            let mut g = self.inner.write();
            if let Some(disp) = g
                .viewer
                .as_mut()
                .filter(|v| v.id == id && !v.expired())
                .and_then(|v| v.displays.get_mut(display_index))
            {
                disp.request_keyframe_locked();
            } else {
                return Err(());
            }
        }
        if rendered > 0 {
            let already_confirmed = {
                let mut g = self.inner.write();
                let Some(v) = g.viewer.as_mut().filter(|v| v.id == id && !v.expired()) else {
                    return Err(());
                };
                let Some(disp) = v.displays.get_mut(display_index) else {
                    return Err(());
                };
                if rendered == disp.rendered {
                    if request_keyframe {
                        // Keep the watchdog alive while the decoder recovers on a fresh IDR.
                        disp.refreshed = Instant::now();
                    }
                    true
                } else {
                    false
                }
            };
            if !already_confirmed && !self.confirm_frame_for(id, display_index, rendered) {
                return Err(());
            }
        }
        loop {
            let notify = {
                let mut g = self.inner.write();
                let Some(disp) = g
                    .viewer
                    .as_mut()
                    .filter(|v| v.id == id && !v.expired())
                    .and_then(|v| v.displays.get_mut(display_index))
                else {
                    return Err(());
                };
                if let Some(mut pkt) = Self::pop_next_packet_locked(disp, after) {
                    pkt.cursor = self.effective_cursor_opt_for(&g, display_index, pkt.cursor);
                    return Ok(pkt);
                }
                Arc::clone(&disp.frame_notify)
            };
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut g = self.inner.write();
                let Some(disp) = g
                    .viewer
                    .as_mut()
                    .filter(|v| v.id == id && !v.expired())
                    .and_then(|v| v.displays.get_mut(display_index))
                else {
                    return Err(());
                };
                if let Some(mut pkt) = Self::pop_next_packet_locked(disp, after) {
                    pkt.cursor = self.effective_cursor_opt_for(&g, display_index, pkt.cursor);
                    return Ok(pkt);
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(250), notified).await;
        }
    }

    fn pop_next_packet_locked(disp: &mut ViewerDisplay, after: u64) -> Option<ViewerPacket> {
        while let Some(front) = disp.queue.front() {
            if front.seq <= after {
                disp.queue.pop_front();
            } else {
                return disp.queue.pop_front();
            }
        }
        // Compatibility fallback if legacy tests populated `disp.frame` directly without `push_*`.
        if disp.seq > after {
            if let Some(frame) = disp.frame.clone() {
                return Some(ViewerPacket {
                    seq: disp.seq,
                    cursor: frame.cursor,
                    kind: ViewerPacketKind::Jpeg {
                        width: frame.width,
                        height: frame.height,
                        is_still_refresh: false,
                        data: Arc::from(frame.jpeg.as_slice()),
                    },
                });
            }
        }
        None
    }

    /// Backwards-compatible wrapper used by existing tests.
    pub async fn wait_desktop_frame_raw(
        &self,
        id: &str,
        after: u64,
        rendered: u64,
    ) -> Result<(u64, Arc<DesktopFrame>, Option<(f32, f32)>), ()> {
        let pkt = self.wait_desktop_packet(id, after, rendered, false).await?;
        let frame = match pkt.kind {
            ViewerPacketKind::Jpeg {
                width,
                height,
                data,
                ..
            } => Arc::new(DesktopFrame {
                width,
                height,
                cursor: pkt.cursor,
                jpeg: data.to_vec(),
            }),
            _ => return Err(()),
        };
        Ok((pkt.seq, frame, pkt.cursor))
    }

    fn map_global_cursor_to_display(
        g: &RuntimeInner,
        display_index: usize,
        global_norm: (f32, f32),
    ) -> Option<(f32, f32)> {
        let v = g.viewer.as_ref()?;
        let disp = v.displays.get(display_index)?;
        if v.displays.len() <= 1 {
            return Some(global_norm);
        }
        let remote_screen = match &g.active_target {
            ActiveTarget::Remote {
                device_id, screen, ..
            } if *device_id == v.peer => screen,
            _ => g.peers.get(&v.peer).map(|p| &p.screen)?,
        };
        let rx = remote_screen.virtual_x as f32
            + ((remote_screen.virtual_width - 1).max(1) as f32) * global_norm.0;
        let ry = remote_screen.virtual_y as f32
            + ((remote_screen.virtual_height - 1).max(1) as f32) * global_norm.1;
        let rm = &disp.remote_monitor;
        let rl = rm.x as f32;
        let rt = rm.y as f32;
        let rr = (rm.x + rm.width.max(2)) as f32;
        let rb = (rm.y + rm.height.max(2)) as f32;
        if rx >= rl && rx < rr && ry >= rt && ry < rb {
            let lx = ((rx - rl) / (rm.width - 1).max(1) as f32).clamp(0.0, 1.0);
            let ly = ((ry - rt) / (rm.height - 1).max(1) as f32).clamp(0.0, 1.0);
            Some((lx, ly))
        } else {
            None
        }
    }

    fn effective_cursor_opt_for(
        &self,
        g: &RuntimeInner,
        display_index: usize,
        fallback: Option<(f32, f32)>,
    ) -> Option<(f32, f32)> {
        // Once active remote control starts, the Host's absolute cursor position is the single
        // source of truth (matching the exact `MouseMoveAbs` sent to Windows). Never bounce back
        // to delayed video-frame cursor samples.
        if self.desktop_viewer_active.load(Ordering::Acquire) {
            if let Some(live) = unpack_cursor(self.desktop_cursor_packed.load(Ordering::Acquire)) {
                return Self::map_global_cursor_to_display(g, display_index, live);
            }
        }
        fallback
    }

    /// Event-driven live cursor & cursor-shape stream for active headless desktop rendering.
    /// - In native hardware-cursor mode (Windows Host): wakes immediately on session activation
    ///   and whenever the remote Windows OS cursor shape changes (I-beam, pointer, resize, custom),
    ///   emitting ZERO IPC traffic while moving the hardware cursor.
    /// - In software SVG-cursor mode (macOS/Linux Host): wakes on every cursor position or shape change
    ///   and maps global remote coords into this specific display (hiding the SVG when on another monitor).
    pub async fn wait_desktop_cursor_state(
        &self,
        id: &str,
        after_seq: u32,
    ) -> Result<DesktopCursorUpdate, ()> {
        self.wait_desktop_cursor_state_for(id, 0, after_seq).await
    }

    pub async fn wait_desktop_cursor_state_for(
        &self,
        id: &str,
        display_index: usize,
        after_seq: u32,
    ) -> Result<DesktopCursorUpdate, ()> {
        loop {
            let state_notify = {
                let g = self.inner.read();
                let Some(v) = g
                    .viewer
                    .as_ref()
                    .filter(|v| v.id == id && !v.expired() && v.displays.len() > display_index)
                else {
                    return Err(());
                };
                if let Some(update) = self.try_read_cursor_update_locked(&g, display_index, after_seq) {
                    return Ok(update);
                }
                Arc::clone(&v.state_notify)
            };
            let cur_notified = self.desktop_cursor_notify.notified();
            let st_notified = state_notify.notified();
            tokio::pin!(cur_notified);
            tokio::pin!(st_notified);
            cur_notified.as_mut().enable();
            st_notified.as_mut().enable();
            // Re-check after arming notifications to prevent lost wakeups.
            {
                let g = self.inner.read();
                if g.viewer
                    .as_ref()
                    .filter(|v| v.id == id && !v.expired() && v.displays.len() > display_index)
                    .is_none()
                {
                    return Err(());
                }
                if let Some(update) = self.try_read_cursor_update_locked(&g, display_index, after_seq) {
                    return Ok(update);
                }
            }
            tokio::select! {
                _ = cur_notified => {}
                _ = st_notified => {}
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    }

    fn try_read_cursor_update_locked(
        &self,
        g: &RuntimeInner,
        display_index: usize,
        after_seq: u32,
    ) -> Option<DesktopCursorUpdate> {
        if !self.desktop_viewer_active.load(Ordering::Acquire) {
            return None;
        }
        let native = self.desktop_native_cursor.load(Ordering::Acquire);
        if native {
            let seq = (self.desktop_cursor_shape_seq.load(Ordering::Acquire) & 0x7FFF_FFFF).max(1)
                | 0x8000_0000;
            if seq != after_seq {
                let (x, y) = unpack_cursor(self.desktop_cursor_packed.load(Ordering::Acquire))
                    .unwrap_or((0.5, 0.5));
                let shape = self.desktop_cursor_shape.read().clone();
                return Some(DesktopCursorUpdate {
                    seq,
                    x,
                    y,
                    native_cursor: true,
                    shape,
                });
            }
            None
        } else {
            let seq = self.desktop_cursor_seq.load(Ordering::Acquire) & 0x7FFF_FFFF;
            if seq != after_seq {
                if let Some(global) =
                    unpack_cursor(self.desktop_cursor_packed.load(Ordering::Acquire))
                {
                    let (x, y, shape) =
                        match Self::map_global_cursor_to_display(g, display_index, global) {
                            Some((lx, ly)) => (lx, ly, self.desktop_cursor_shape.read().clone()),
                            None => (-1.0, -1.0, DesktopCursorShape::Hidden),
                        };
                    return Some(DesktopCursorUpdate {
                        seq,
                        x,
                        y,
                        native_cursor: false,
                        shape,
                    });
                }
            }
            None
        }
    }

    /// Backwards-compatible wrapper for existing unit tests.
    pub async fn wait_desktop_cursor(&self, id: &str, after_seq: u32) -> Result<(u32, f32, f32), ()> {
        let u = self.wait_desktop_cursor_state(id, after_seq).await?;
        Ok((u.seq, u.x, u.y))
    }

    /// Event-driven wait for viewer presentation state changes (replaces 16ms polling loop).
    pub async fn wait_viewer_state(&self, id: &str, already_shown: bool) -> Option<bool> {
        let (active, state_notify) = {
            let g = self.inner.read();
            let v = g.viewer.as_ref().filter(|v| v.id == id && !v.expired())?;
            (v.phase != Phase::Waiting, Arc::clone(&v.state_notify))
        };
        if active && !already_shown {
            return Some(true);
        }
        let notified = state_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        {
            let g = self.inner.read();
            let v = g.viewer.as_ref().filter(|v| v.id == id && !v.expired())?;
            let now_active = v.phase != Phase::Waiting;
            if now_active && !already_shown {
                return Some(true);
            }
        }
        let wait = if already_shown {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(250)
        };
        let _ = tokio::time::timeout(wait, notified).await;
        self.viewer_active(id)
    }

    pub fn next_desktop_frame(&self, id: &str, after: u64) -> Option<ViewFrame> {
        let (seq, frame) = {
            let g = self.inner.read();
            let disp = g
                .viewer
                .as_ref()
                .filter(|v| v.id == id && !v.expired())
                .and_then(|v| v.displays.first())
                .filter(|d| d.seq > after)?;
            (disp.seq, disp.frame.clone()?)
        };
        Some(ViewFrame {
            seq,
            jpeg: BASE64.encode(&frame.jpeg),
            cursor: frame.cursor,
        })
    }

    pub fn confirm_frame(&self, id: &str, seq: u64) -> bool {
        self.confirm_frame_for(id, 0, seq)
    }

    pub fn confirm_frame_for(&self, id: &str, display_index: usize, seq: u64) -> bool {
        let notify = {
            let mut g = self.inner.write();
            let Some(v) = g.viewer.as_mut().filter(|v| v.id == id) else {
                return false;
            };
            if v.expired() {
                return false;
            }
            let Some(disp) = v.displays.get_mut(display_index) else {
                return false;
            };
            if seq <= disp.rendered || seq > disp.seq || (!disp.has_visual_frame && disp.frame.is_none()) {
                return false;
            }
            let now = Instant::now();
            disp.rendered = seq;
            disp.refreshed = now;
            disp.painted = true;
            let all_painted = v.displays.iter().all(|d| d.painted);
            let transitioned = v.phase == Phase::Waiting && all_painted;
            if transitioned {
                // Multi-monitor cold-boot safety: reset `refreshed` across all displays when the
                // final display paints so an earlier display cannot expire before `window_ready`.
                for d in &mut v.displays {
                    d.refreshed = now;
                }
                v.phase = Phase::Painted;
            }
            transitioned.then(|| Arc::clone(&v.state_notify))
        };
        if let Some(n) = notify {
            n.notify_waiters();
        }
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
        let now = Instant::now();
        for d in &mut v.displays {
            d.refreshed = now;
        }
        v.phase = Phase::Visible;
        true
    }

    // The input router is independent of the WebView. A hung window must
    // never keep keyboard ownership, even if an IPC event was lost.
    pub(super) fn expire_view(&self) -> bool {
        let fallback_key = self
            .inner
            .read()
            .viewer
            .as_ref()
            .filter(|v| v.needs_multi_fallback())
            .map(|v| v.key);
        if let Some(key) = fallback_key {
            if self.fallback_multi_to_single(key, "secondary_timeout") {
                return false;
            }
        }
        let key = self.inner.read().viewer.as_ref().filter(|v| v.expired()).map(|v| v.key);
        if let Some(key) = key {
            self.end_view(key);
            return true;
        }
        false
    }

    /// When a multi-monitor extended attempt fails before becoming active (e.g. a secondary
    /// display stream disconnects, times out, or fails to open its window), seamlessly fall back
    /// to sharing the single edge-matched Host monitor instead of aborting headless mode.
    pub(super) fn fallback_multi_to_single(&self, key: [u8; 32], reason: &'static str) -> bool {
        let switched = {
            let mut g = self.inner.write();
            let Some(v) = g.viewer.as_ref() else {
                return false;
            };
            if v.key != key || v.displays.len() <= 1 || v.phase == Phase::Active {
                return false;
            }
            let peer = v.peer.clone();
            let edge = v.edge;
            let entry_cursor = v.entry_cursor;
            g.desktop_multi_fallback_until
                .insert(peer.clone(), Instant::now() + Duration::from_secs(60));
            g.close_view();
            self.start_viewer_locked(&mut g, &peer, edge, entry_cursor, false)
        };
        if switched {
            tracing::warn!(
                target: "crosslink_audit",
                event = "desktop.multi_fallback",
                reason
            );
            self.push_log(
                "desktop.multi_fallback",
                "info",
                "扩展屏暂不可用，已自动切换为对应侧单屏共用",
            );
        }
        switched
    }

    pub(super) fn end_display_stream(
        &self,
        key: [u8; 32],
        display_index: usize,
        reason: &'static str,
    ) {
        if display_index >= 1 {
            if self.fallback_multi_to_single(key, reason) {
                return;
            }
            let mut g = self.inner.write();
            if let Some(v) = g
                .viewer
                .as_ref()
                .filter(|v| v.key == key && v.displays.len() > 1)
            {
                let peer = v.peer.clone();
                g.desktop_multi_fallback_until
                    .insert(peer, Instant::now() + Duration::from_secs(30));
            }
        }
        self.end_view(key);
    }

    pub fn fallback_or_dismiss_view(&self, id: &str, reason: &'static str) {
        let target = {
            let g = self.inner.read();
            g.viewer
                .as_ref()
                .filter(|v| v.id == id)
                .map(|v| (v.key, v.displays.len() > 1 && v.phase != Phase::Active))
        };
        if let Some((key, can_fallback)) = target {
            if can_fallback && self.fallback_multi_to_single(key, reason) {
                return;
            }
            self.end_view(key);
        }
    }

    pub fn dismiss_view(&self, id: &str) {
        let key = self.inner.read().viewer.as_ref().filter(|v| v.id == id).map(|v| v.key);
        if let Some(key) = key { self.end_view(key); }
    }

    pub(super) fn end_view(&self, key: [u8; 32]) {
        let had_visual = {
            let mut g = self.inner.write();
            let Some(v) = g.viewer.as_ref().filter(|v| v.key == key) else {
                return;
            };
            let visual = v.displays.iter().any(|d| d.has_visual_frame);
            self.recover_view(&mut g);
            visual
        };
        self.broadcast_topology_sync();
        let preview = if had_visual {
            "工作机画面连接已中断，键鼠已回到本机"
        } else {
            "未收到工作机画面（若工作机已锁屏、或通过已最小化/断开的 RDP 远程桌面登录，请改用本地控制台与虚拟显示器），键鼠已回到本机"
        };
        self.emit_overlay(OverlayEffectEvent::HandoffToast {
            from_device: "无屏模式".into(),
            kind: "连接中断".into(),
            preview: preview.into(),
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
