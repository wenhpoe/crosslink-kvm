//! The configured role is the user's intent. A process exit, an offline peer or
//! missing macOS permission may stop the runtime without changing that intent.
use super::{AppConfig, DeviceRole, KvmEngine};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

pub(super) async fn notify_release(
    tx: Option<tokio::sync::mpsc::Sender<super::ControlMessage>>,
    cancelled: Option<String>,
) {
    use super::{ControlMessage, InputEvent};
    let Some(tx) = tx else { return };
    let send = async {
        if let Some(transfer_id) = cancelled {
            tx.send(ControlMessage::FileDragCancel { transfer_id })
                .await?;
        }
        tx.send(ControlMessage::Input(InputEvent::ReleaseAll))
            .await?;
        tx.send(ControlMessage::Leave).await
    };
    // An unresponsive peer must not lock out Stop or Quit while pausing.
    if !matches!(
        tokio::time::timeout(Duration::from_secs(1), send).await,
        Ok(Ok(()))
    ) {
        tracing::warn!(target: "crosslink_audit", event = "focus.leave_failed");
    }
}

fn validate_pin(pin: &str) -> Result<(), String> {
    if pin.len() != 6 || !pin.bytes().all(|b| b.is_ascii_digit()) {
        return Err("请输入 6 位数字配对 PIN".into());
    }
    Ok(())
}

pub(super) fn endpoint(raw: &str, default_port: u16) -> Result<String, String> {
    let invalid = || "主控地址或端口无效".to_string();
    let raw = raw.trim();
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return (addr.port() != 0 && !addr.ip().is_unspecified())
            .then(|| addr.to_string())
            .ok_or_else(invalid);
    }
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return (default_port != 0 && !ip.is_unspecified())
            .then(|| SocketAddr::new(ip, default_port).to_string())
            .ok_or_else(invalid);
    }
    let (host, port) = match raw.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().map_err(|_| invalid())?),
        None => (raw, default_port),
    };
    let valid_label = |s: &str| {
        !s.is_empty()
            && s.len() <= 63
            && !s.starts_with('-')
            && !s.ends_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if port == 0
        || host.len() > 253
        || !host.trim_end_matches('.').split('.').all(valid_label)
        || host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return Err(invalid());
    }
    Ok(format!("{host}:{port}"))
}

enum Start {
    Host,
    Client { address: String, pin: String },
}

impl Start {
    fn saved(config: &AppConfig) -> Result<Option<Self>, String> {
        if config.preferred_role == DeviceRole::Stopped || config.session_paused.is_none() {
            return Ok(None);
        }
        validate_pin(&config.pin)?;
        match config.preferred_role {
            DeviceRole::Client => Ok(Some(Self::Client {
                address: endpoint(&config.last_host_addr, config.port)?,
                pin: config.pin.clone(),
            })),
            DeviceRole::Host if config.port == 0 => Err("主控监听端口无效".into()),
            DeviceRole::Host => Ok(Some(Self::Host)),
            DeviceRole::Stopped => Ok(None),
        }
    }
}

impl KvmEngine {
    /// Legacy Stop did not clear preferred_role. Only import a positively
    /// identified, still active session for this device. Never infer it from IPs.
    pub fn migrate_legacy_session(&self, previous: impl FnOnce(&str, DeviceRole) -> Option<bool>) {
        let mut g = self.inner.write();
        if g.config.session_paused.is_some() {
            return;
        }
        let role = g.config.preferred_role;
        let paused = if role != DeviceRole::Stopped {
            previous(&g.config.device_id, role)
        } else {
            None
        };
        if paused.is_none() {
            g.config.preferred_role = DeviceRole::Stopped;
        }
        g.config.session_paused = Some(paused.unwrap_or(false));
        if g.config.save_to(&self.config_file).is_err() {
            g.config.preferred_role = DeviceRole::Stopped;
        }
        tracing::info!(target: "crosslink_audit", event = "session.migrated", role = ?g.config.preferred_role);
    }

    pub(super) fn save_session(
        &self,
        config: &mut AppConfig,
        role: DeviceRole,
        paused: bool,
    ) -> Result<(), String> {
        config.preferred_role = role;
        config.session_paused = Some(paused && role != DeviceRole::Stopped);
        config
            .save_to(&self.config_file)
            .map_err(|e| format!("保存共享状态失败: {e}"))
    }

    pub async fn start_host(self: &Arc<Self>) -> Result<(), String> {
        let _guard = self.session_gate.lock().await;
        {
            let g = self.inner.read();
            validate_pin(&g.config.pin)?;
            if g.config.port == 0 {
                return Err("主控监听端口无效".into());
            }
        }
        self.replace_session(Start::Host, false, false).await
    }

    pub async fn start_client(
        self: &Arc<Self>,
        host_addr: String,
        pin: String,
    ) -> Result<(), String> {
        let _guard = self.session_gate.lock().await;
        let pin = pin.trim().to_string();
        validate_pin(&pin)?;
        let address = endpoint(&host_addr, self.inner.read().config.port)?;
        self.replace_session(Start::Client { address, pin }, false, false)
            .await
    }

    async fn replace_session(
        self: &Arc<Self>,
        start: Start,
        paused: bool,
        restoring: bool,
    ) -> Result<(), String> {
        if self.closing.load(Ordering::Acquire) {
            return Err("应用正在退出".into());
        }
        if self.local_role() != DeviceRole::Stopped || self.inner.read().session_task.is_some() {
            self.stop_runtime().await;
        }
        let result = match start {
            Start::Host => self.run_host(paused).await,
            Start::Client { address, pin } => self.run_client(address, pin, paused).await,
        };
        if result.is_err() {
            self.stop_runtime().await;
            if !restoring {
                self.save_session(&mut self.inner.write().config, DeviceRole::Stopped, false)?;
            }
        }
        result
    }

    /// An explicit Stop cancels even a pending restore that is waiting for permission.
    pub async fn stop(self: &Arc<Self>) -> Result<(), String> {
        let _guard = self.session_gate.lock().await;
        let saved = self.save_session(&mut self.inner.write().config, DeviceRole::Stopped, false);
        self.stop_runtime().await;
        saved
    }

    pub async fn shutdown(self: &Arc<Self>) {
        self.closing.store(true, Ordering::Release);
        self.viewer_session_notify.notify_waiters();
        let _guard = self.session_gate.lock().await;
        self.stop_runtime().await;
    }

    pub(super) async fn join_session(&self) {
        let task = {
            let mut g = self.inner.write();
            if let Some(stop) = g.session_shutdown.take() {
                stop.send_replace(true);
            }
            g.session_task.take()
        };
        if let Some(mut task) = task {
            match tokio::time::timeout(Duration::from_secs(2), &mut task).await {
                Ok(Ok(())) => (),
                Ok(Err(_)) => {
                    tracing::warn!(target: "crosslink_audit", event = "session.task_failed")
                }
                Err(_) => {
                    tracing::warn!(target: "crosslink_audit", event = "session.stop_timeout");
                    task.abort();
                    let _ = task.await;
                }
            }
        }
    }

    pub(super) async fn restore_session(self: &Arc<Self>) -> Result<(), String> {
        let _guard = self.session_gate.lock().await;
        let (plan, paused) = {
            let g = self.inner.read();
            if g.role != DeviceRole::Stopped || self.closing.load(Ordering::Acquire) {
                return Ok(());
            }
            (
                Start::saved(&g.config)?,
                g.config.session_paused.unwrap_or(false),
            )
        };
        let Some(plan) = plan else { return Ok(()) };
        #[cfg(target_os = "macos")]
        if matches!(plan, Start::Host)
            && !crosslink_input::check_platform_diagnostics().capture_ready
        {
            self.push_log(
                "session.permission_pending",
                "warn",
                "等待系统辅助功能授权后恢复主控",
            );
            self.emit_snapshot().await;
            return Ok(());
        }
        self.replace_session(plan, paused, true).await?;
        tracing::info!(target: "crosslink_audit", event = "session.restored", role = ?self.local_role(), paused);
        Ok(())
    }

    // A rejected pairing needs new user input. Only transport failures should retry.
    pub(super) async fn pairing_rejected(
        self: &Arc<Self>,
        stop: &tokio::sync::watch::Receiver<bool>,
    ) {
        let saved = {
            let mut g = self.inner.write();
            if *stop.borrow() || g.role != DeviceRole::Client {
                return;
            }
            g.role = DeviceRole::Stopped;
            g.paused = false;
            g.client_status_message = "配对失败，请核对主控地址和 PIN 后重新连接".into();
            self.paused_atomic.store(false, Ordering::Release);
            self.save_session(&mut g.config, DeviceRole::Stopped, false)
        };
        self.client_injector.write().take();
        self.refresh_beacon();
        if let Err(error) = saved {
            self.push_log("session.save_failed", "error", error);
        }
        self.push_log("client.rejected", "warn", "配对失败，已停止自动重试");
        self.emit_snapshot().await;
    }

    pub(super) async fn try_restore(self: &Arc<Self>) {
        if let Err(error) = self.restore_session().await {
            self.push_log(
                "session.restore_failed",
                "warn",
                format!("无法恢复上次共享: {error}"),
            );
            self.emit_snapshot().await;
        }
    }
}
