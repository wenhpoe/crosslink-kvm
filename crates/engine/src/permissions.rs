use super::{ActiveTarget, ControlMessage, KvmEngine};
use crosslink_input::check_platform_diagnostics;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// Only advance the delivered state after enqueueing. A full control queue
/// should delay a permission change, never disable the watcher permanently.
fn notify_host(
    tx: &mpsc::Sender<ControlMessage>,
    delivered: &mut Option<bool>,
    inject_ready: bool,
) -> bool {
    if *delivered == Some(inject_ready) {
        return true;
    }
    match tx.try_send(ControlMessage::PermissionStatus { inject_ready }) {
        Ok(()) => *delivered = Some(inject_ready),
        Err(mpsc::error::TrySendError::Closed(_)) => return false,
        Err(mpsc::error::TrySendError::Full(_)) => {
            tracing::trace!(target: "crosslink_count", queue_full = 1u64);
        }
    }
    true
}

pub(super) fn report_permissions(
    tx: mpsc::Sender<ControlMessage>,
    mut stop: watch::Receiver<bool>,
) {
    let mut delivered = None;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(2));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = ticker.tick() => {
                    let ready = check_platform_diagnostics().inject_ready;
                    if !notify_host(&tx, &mut delivered, ready) {
                        break;
                    }
                }
            }
        }
    });
}

impl KvmEngine {
    #[cfg(target_os = "macos")]
    pub(super) async fn watch_macos_permissions(self: &Arc<Self>) {
        use super::DeviceRole;
        use std::sync::atomic::Ordering;
        use std::time::Instant;

        let mut ticker = tokio::time::interval(Duration::from_secs(2));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous = None;
        while !self.closing.load(Ordering::Acquire) {
            ticker.tick().await;
            let diag = check_platform_diagnostics();
            let current = (diag.capture_ready, diag.inject_ready, diag.warnings.len());
            *self.cached_diagnostics.write() = (Instant::now(), diag);
            if previous == Some(current) {
                continue;
            }
            {
                let _guard = self.session_gate.lock().await;
                if !current.0 && self.local_role() == DeviceRole::Host {
                    self.stop_runtime().await;
                }
                if previous.map(|state| state.0) != Some(current.0) {
                    if current.0 {
                        self.install_standalone_hotkey();
                    } else {
                        self.standalone_hotkey.write().take();
                    }
                }
            }
            previous = Some(current);
            self.try_restore().await;
            self.emit_snapshot().await;
        }
    }

    pub(super) fn peer_permission_changed(
        self: &Arc<Self>,
        id: &str,
        name: &str,
        ready: bool,
        source: &mpsc::Sender<ControlMessage>,
    ) {
        let release = {
            let mut g = self.inner.write();
            let Some(peer) = g.peers.get_mut(id) else {
                return;
            };
            if !peer.control_tx.same_channel(source) || peer.inject_ready == Some(ready) {
                return;
            }
            peer.inject_ready = Some(ready);
            !ready
                && matches!(&g.active_target, ActiveTarget::Remote {device_id, ..} if device_id == id)
        };
        self.bump_hot_version();
        if ready {
            self.push_log(
                "permissions.granted",
                "info",
                format!("{name} 已完成系统辅助功能授权，可以无缝切屏控制！"),
            );
        } else {
            self.push_log("permissions.denied", "warn", format!("{name} 尚未授予系统辅助功能权限，已临时禁止鼠标切入以防失控；请在 {name} 点击「一键修复权限」"));
        }
        let eng = self.clone();
        let source = source.clone();
        tokio::spawn(async move {
            if release {
                eng.release_focus(Some(&source)).await;
            }
            eng.emit_snapshot().await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_pressure_delays_but_does_not_lose_permission_changes() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut delivered = None;
        assert!(notify_host(&tx, &mut delivered, false));
        assert!(notify_host(&tx, &mut delivered, true));
        assert_eq!(delivered, Some(false));
        assert!(matches!(
            rx.try_recv(),
            Ok(ControlMessage::PermissionStatus {
                inject_ready: false
            })
        ));
        assert!(notify_host(&tx, &mut delivered, true));
        assert!(matches!(
            rx.try_recv(),
            Ok(ControlMessage::PermissionStatus { inject_ready: true })
        ));
        assert!(notify_host(&tx, &mut delivered, true));
        assert!(rx.try_recv().is_err());
        drop(rx);
        assert!(!notify_host(&tx, &mut delivered, false));
    }
}
