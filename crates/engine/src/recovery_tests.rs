use super::*;
use tempfile::TempDir;

// The WASAPI enumerator is process-wide but its COM apartment belongs to the
// first probing thread. Separate test runtimes must not share that device.
pub(super) fn is_audio_capture_supported() -> bool {
    false
}

// Exercise the host listener without installing system-wide hooks.
struct NoCapture;

impl InputCaptureHandle for NoCapture {
    fn enter_remote_mode(&self, _: i32, _: i32) {}
    fn exit_remote_mode(&self, _: i32, _: i32) {}
    fn is_remote_captured(&self) -> bool {
        false
    }
    fn stop(&self) {}
}

pub(super) fn start_capture() -> Result<
    (
        Box<dyn InputCaptureHandle>,
        std::sync::mpsc::Receiver<CapturedEvent>,
    ),
    crosslink_input::InputError,
> {
    Ok((Box::new(NoCapture), std::sync::mpsc::channel().1))
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn paused_host_reopens_saved_port_after_exit_and_stop_cancels_next_restore() {
    let dir = TempDir::new().unwrap();
    let original = isolated_engine(&dir);
    let addr = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    original.inner.write().config.port = addr.port();
    original.start_host().await.unwrap();
    original.set_paused(true).await.unwrap();
    original.shutdown().await;
    let restarted = isolated_engine(&dir);
    restarted.restore_session().await.unwrap();
    assert_eq!(restarted.local_role(), DeviceRole::Host);
    assert!(restarted.paused_atomic.load(Ordering::Acquire));
    let pin = original.inner.read().config.pin.clone();
    let _connected = connect_handshake(
        &addr.to_string(),
        ChannelKind::ControlInput,
        mock_host(),
        ScreenInfo::default(),
        &pin,
    )
    .await
    .unwrap();
    restarted.stop().await.unwrap();
    let next = isolated_engine(&dir);
    next.restore_session().await.unwrap();
    assert_eq!(next.local_role(), DeviceRole::Stopped);
    assert!(!next.inner.read().paused);
    TcpListener::bind(addr).await.unwrap();
}

fn isolated_engine(dir: &TempDir) -> Arc<KvmEngine> {
    KvmEngine::with_storage(
        dir.path().join("config.json"),
        ClipboardVault::load_from_path(dir.path().join("vault.json")),
    )
}

fn simulate_running(engine: &KvmEngine, role: DeviceRole) {
    let mut g = engine.inner.write();
    g.role = role;
    g.config.preferred_role = role;
    g.config.session_paused = Some(false);
    g.config.save_to(&engine.config_file).unwrap();
}

#[tokio::test]
async fn stop_survives_restart_and_stale_settings() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    simulate_running(&engine, DeviceRole::Host);
    let stale = engine.inner.read().config.clone();
    engine.stop().await.unwrap();
    engine.update_config(stale).await.unwrap();
    let next = isolated_engine(&dir);
    assert_eq!(next.inner.read().config.preferred_role, DeviceRole::Stopped);
}

#[tokio::test]
async fn pause_is_durable_before_exit_even_if_no_exit_callback_fires() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    simulate_running(&engine, DeviceRole::Client);
    engine.set_paused(true).await.unwrap();
    let next = isolated_engine(&dir);
    assert_eq!(next.inner.read().config.session_paused, Some(true));
    engine.set_paused(false).await.unwrap();
    assert_eq!(
        AppConfig::load_from(&engine.config_file).session_paused,
        Some(false)
    );
}

#[tokio::test]
async fn upgrade_needs_evidence_once_and_retains_layout() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let mut old = serde_json::to_value(AppConfig::default()).unwrap();
    old.as_object_mut().unwrap().remove("session_paused");
    old["preferred_role"] = "host".into();
    old["peer_positions"] = serde_json::json!({"peer":{"x":1,"y":0}});
    for paused in [None, Some(false), Some(true)] {
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let engine = isolated_engine(&dir);
        engine.migrate_legacy_session(|_, role| {
            assert_eq!(role, DeviceRole::Host);
            paused
        });
        let next = isolated_engine(&dir);
        next.migrate_legacy_session(|_, _| panic!("migrated twice"));
        let g = next.inner.read();
        let expected = if paused.is_some() {
            DeviceRole::Host
        } else {
            DeviceRole::Stopped
        };
        assert_eq!(g.config.preferred_role, expected);
        assert_eq!(g.config.session_paused, Some(paused.unwrap_or(false)));
        assert_eq!(g.config.peer_positions["peer"].x, 1);
    }
}

#[test]
fn connection_address_must_be_usable() {
    use crate::session::endpoint;
    assert_eq!(endpoint(" host.local ", 24800).unwrap(), "host.local:24800");
    assert_eq!(endpoint("127.0.0.1:3030", 24800).unwrap(), "127.0.0.1:3030");
    assert_eq!(endpoint("::1", 24800).unwrap(), "[::1]:24800");
    for invalid in [
        "",
        ":24800",
        "host:0",
        "host:-1",
        "host:65536",
        "0.0.0.0",
        "x/y",
        "http://server",
        "999.2.3.4",
    ] {
        assert!(endpoint(invalid, 24800).is_err());
    }
}

#[tokio::test]
async fn invalid_restart_state_does_not_start_a_session() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    engine.restore_session().await.unwrap();
    assert_eq!(engine.local_role(), DeviceRole::Stopped);
    {
        let mut g = engine.inner.write();
        g.config.preferred_role = DeviceRole::Client;
        g.config.last_host_addr.clear();
    }
    assert!(engine.restore_session().await.is_err());
    {
        let mut g = engine.inner.write();
        g.config.last_host_addr = "127.0.0.1".into();
        g.config.pin.clear();
    }
    assert!(engine.restore_session().await.is_err());
    assert!(engine.inner.read().session_task.is_none());
}

#[cfg(any(windows, target_os = "macos"))]
#[tokio::test]
async fn stop_during_reconnect_cancels_the_pending_handshake() {
    let dir = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = isolated_engine(&dir);
    let addr = listener.local_addr().unwrap().to_string();
    engine.start_client(addr, generate_pin()).await.unwrap();
    let _pending = tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), engine.stop())
        .await
        .unwrap()
        .unwrap();
    let restarted = isolated_engine(&dir);
    restarted.restore_session().await.unwrap();
    assert_eq!(restarted.local_role(), DeviceRole::Stopped);
    assert!(engine.inner.read().session_task.is_none());
}

#[cfg(any(windows, target_os = "macos"))]
#[tokio::test]
async fn restored_client_connects_when_host_starts_later_and_keeps_pause() {
    let dir = TempDir::new().unwrap();
    let addr = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let original = isolated_engine(&dir);
    let pin = generate_pin();
    original
        .start_client(addr.to_string(), pin.clone())
        .await
        .unwrap();
    original.set_paused(true).await.unwrap();
    original.shutdown().await;
    let client = isolated_engine(&dir);
    client.restore_session().await.unwrap();
    let task_id = client.inner.read().session_task.as_ref().unwrap().id();
    client.restore_session().await.unwrap();
    assert_eq!(
        task_id,
        client.inner.read().session_task.as_ref().unwrap().id()
    );
    assert!(client.paused_atomic.load(Ordering::Acquire));
    tokio::time::timeout(Duration::from_secs(6), async {
        while !client.inner.read().client_status_message.contains("重试") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let listener = TcpListener::bind(addr).await.unwrap();
    let (socket, peer) = tokio::time::timeout(Duration::from_secs(6), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut conn = accept_handshake(socket, peer, mock_host(), ScreenInfo::default(), &pin)
        .await
        .unwrap();
    assert_eq!(conn.channel, ChannelKind::ControlInput);
    let status = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let ControlMessage::PermissionStatus { inject_ready } =
                conn.reader.recv::<ControlMessage>().await.unwrap()
            {
                break inject_ready;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(status, check_platform_diagnostics().inject_ready);
    let snap = client.snapshot().await;
    assert_eq!(snap.client_connected_host.as_deref(), Some("test-host"));
    assert!(snap.paused);
    client.set_paused(false).await.unwrap();
    client.shutdown().await;
    let latest = AppConfig::load_from(&client.config_file);
    assert_eq!(latest.preferred_role, DeviceRole::Client);
    assert_eq!(latest.last_host_addr, addr.to_string());
    assert_eq!(latest.session_paused, Some(false));
}

#[tokio::test]
async fn rejected_pairing_does_not_restart_an_unattended_connection() {
    let dir = TempDir::new().unwrap();
    let client = isolated_engine(&dir);
    simulate_running(&client, DeviceRole::Client);
    let (_tx, rx) = watch::channel(false);
    client.pairing_rejected(&rx).await;
    assert_eq!(client.local_role(), DeviceRole::Stopped);
    let reopened = isolated_engine(&dir);
    reopened.restore_session().await.unwrap();
    assert_eq!(reopened.local_role(), DeviceRole::Stopped);
}

fn mock_host() -> DeviceIdentity {
    DeviceIdentity {
        device_id: "test-host".into(),
        device_name: "test-host".into(),
        os: OsKind::MacOS,
        fingerprint: compute_fingerprint("test-host"),
    }
}

#[tokio::test]
async fn revocation_releases_focus_and_an_old_connection_cannot_remove_its_replacement() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let (old, _) = mpsc::channel(4);
    let (tx, mut rx) = mpsc::channel(4);
    let id = "mac";
    let screen = ScreenInfo::default();
    {
        let mut g = engine.inner.write();
        g.role = DeviceRole::Host;
        g.active_target = ActiveTarget::Remote {
            device_id: id.into(),
            device_name: id.into(),
            os: OsKind::MacOS,
            screen: screen.clone(),
            cursor_x: 10,
            cursor_y: 10,
        };
        g.peers.insert(
            id.into(),
            PeerHandle {
                identity: mock_host(),
                ip: "127.0.0.1".into(),
                mac_address: None,
                audio_supported: false,
                audio_streaming: false,
                virtual_display_supported: false,
                screen_streaming: false,
                inject_ready: Some(true),
                screen,
                rtt_ms: None,
                control_tx: tx.clone(),
                bulk_tx: None,
                udp_peer: None,
                shutdown_tx: watch::channel(false).0,
            },
        );
    }
    engine
        .remove_peer_and_recover_focus(id, id, Some(&old))
        .await;
    engine.peer_permission_changed(id, id, false, &old);
    assert_eq!(engine.inner.read().peers[id].inject_ready, Some(true));
    engine.peer_permission_changed(id, id, false, &tx);
    tokio::time::timeout(Duration::from_secs(2), async {
        while rx.recv().await != Some(ControlMessage::Leave) {}
    })
    .await
    .unwrap();
    assert!(matches!(
        engine.inner.read().active_target,
        ActiveTarget::Local
    ));
    engine.peer_permission_changed(id, id, true, &tx);
    assert_eq!(engine.inner.read().peers[id].inject_ready, Some(true));
    assert!(matches!(
        engine.inner.read().active_target,
        ActiveTarget::Local
    ));
}
