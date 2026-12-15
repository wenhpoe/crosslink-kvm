use super::*;
use crate::recovery_tests::isolated_engine;
use crosslink_net::crypto::{compute_auth_proof, verify_auth_proof};
use image::ImageEncoder;
use tempfile::TempDir;

fn route(engine: &Arc<KvmEngine>, event: CapturedEvent) {
    let cap: Arc<Box<dyn InputCaptureHandle>> = Arc::new(Box::new(crate::recovery_tests::NoCapture));
    let mut before = Instant::now() - Duration::from_secs(5);
    if matches!(event, CapturedEvent::RemoteInput(_)) {
        engine.last_switch_ms.store(0, Ordering::Release);
    }
    engine.process_host_captured_event(
        event,
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut None,
        &tokio::runtime::Handle::current(),
    );
}

#[tokio::test]
async fn left_edge_round_trip_preserves_height_and_right_edge_controls_mac() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let mut rx = configure(&engine);
    let mut mac = configure_mac(&engine);
    let left = || CapturedEvent::LocalMouseMove { x: 0, y: 270 };
    route(&engine, left());
    let id = {
        let g = engine.inner.read();
        assert!(matches!(g.active_target, ActiveTarget::Local));
        g.viewer.as_ref().unwrap().id.clone()
    };
    render(&engine, &id);
    route(&engine, left());
    assert!(matches!(rx.try_recv(), Ok(ControlMessage::DesktopStream(Some(_)))));
    assert!(matches!(rx.try_recv(), Ok(ControlMessage::Enter { edge: Edge::Right, normalized_pos: 0.25 })));
    route(&engine, CapturedEvent::RemoteInput(InputEvent::MouseMoveRel { dx: 15, dy: 0 }));
    assert!(matches!(engine.inner.read().active_target, ActiveTarget::Local));
    assert!(engine.inner.read().viewer.is_none());
    let mut left_remote = false;
    while let Ok(event) = rx.try_recv() {
        left_remote |= event == ControlMessage::Leave;
    }
    assert!(left_remote);
    engine.last_switch_ms.store(0, Ordering::Release);
    route(&engine, CapturedEvent::LocalMouseMove { x: 1919, y: 270 });
    let mut entered = false;
    while let Ok(event) = mac.try_recv() {
        entered |= matches!(event, ControlMessage::Enter { edge: Edge::Left, .. });
    }
    assert!(entered);
    assert!(engine.inner.read().viewer.is_none());
}

fn configure_mac(engine: &KvmEngine) -> mpsc::Receiver<ControlMessage> {
    let (tx, rx) = mpsc::channel(12);
    let mut g = engine.inner.write();
    g.config.fullscreen_guard_enabled = false;
    g.config.edge_switch_delay_ms = 0;
    g.peers.insert("mac".into(), PeerHandle {
        identity: DeviceIdentity {
            device_id: "mac".into(), device_name: "Mac".into(),
            os: OsKind::MacOS, fingerprint: compute_fingerprint("mac"),
        },
        ip: "127.0.0.1".into(), mac_address: None,
        virtual_display_supported: false, screen_streaming: false,
        desktop_status: DesktopStatus::Unsupported, desktop_capable: false, desktop_v5_capable: false, udp_mouse_abs_capable: false, inject_ready: Some(true),
        screen: ScreenInfo::default(), rtt_ms: None, control_tx: tx, bulk_tx: None, udp_peer: None,
        shutdown_tx: watch::channel(false).0,
    });
    rx
}

#[tokio::test]
async fn superseded_consent_cannot_enable_another_connection() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    {
        let mut g = engine.inner.write();
        g.role = DeviceRole::Client;
        g.grant_id = "new".into();
        g.sender.capable = true;
    }
    assert!(engine.allow_desktop(true, "old".into()).await.is_err());
    assert!(!engine.inner.read().sender.allowed);
}


fn configure(engine: &Arc<KvmEngine>) -> mpsc::Receiver<ControlMessage> {
    let (tx, rx) = mpsc::channel(12);
    let mut g = engine.inner.write();
    g.role = DeviceRole::Host;
    let screen = ScreenInfo::default();
    g.local_screen = screen.clone();
    g.topology = TopologyMap::new(screen.clone());
    g.topology.upsert_client("win".into(), screen.clone(), Some(GridPos { x: -1, y: 0 }));
    g.topology.upsert_client("mac".into(), screen.clone(), Some(GridPos { x: 1, y: 0 }));
    g.config.peer_profiles.entry("win".into()).or_default().display_mode = DisplayMode::Headless;
    g.peers.insert("win".into(), PeerHandle {
        identity: DeviceIdentity {
            device_id: "win".into(), device_name: "work".into(),
            os: OsKind::Windows, fingerprint: compute_fingerprint("win"),
        },
        ip: "127.0.0.1".into(), mac_address: None,
        virtual_display_supported: false, screen_streaming: false,
        desktop_status: DesktopStatus::Ready, desktop_capable: true, desktop_v5_capable: false, udp_mouse_abs_capable: false, inject_ready: Some(true),
        screen, rtt_ms: None, control_tx: tx, bulk_tx: None, udp_peer: None,
        shutdown_tx: watch::channel(false).0,
    });
    rx
}

fn request(engine: &Arc<KvmEngine>) -> (String, [u8; 32]) {
    let mut g = engine.inner.write();
    assert!(!engine.prepare_view(&mut g, "win", Edge::Left));
    assert!(matches!(g.active_target, ActiveTarget::Local));
    let v = g.viewer.as_ref().unwrap();
    (v.id.clone(), v.key)
}

#[tokio::test]
async fn stop_and_revocation_survive_queue_pressure_and_pause() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let mut rx = configure(&engine);
    let (id, _) = request(&engine);
    let (tx, mut status) = watch::channel(DesktopStatus::Ready);
    {
        let mut g = engine.inner.write();
        let control = g.peers["win"].control_tx.clone();
        while control.try_send(ControlMessage::Leave).is_ok() {}
        g.client_control_tx = Some(control);
        g.role = DeviceRole::Client;
        g.paused = true;
        g.grant_id = "current".into();
        g.sender.capable = true;
        g.sender.allowed = true;
        g.sender.status = Some(tx);
    }
    engine.dismiss_view(&id);
    let revoke = engine.allow_desktop(false, "current".into());
    tokio::time::timeout(Duration::from_secs(2), revoke).await.unwrap().unwrap();
    assert!(!engine.inner.read().sender.allowed);
    assert_eq!(*status.borrow_and_update(), DesktopStatus::Paused);
    let mut stopped = false;
    while let Ok(msg) = rx.try_recv() {
        stopped |= msg == ControlMessage::DesktopStream(None);
    }
    assert!(stopped);
    engine.stop().await.unwrap();
    let g = engine.inner.read();
    assert!(!g.sender.allowed && g.grant_id.is_empty() && g.viewer.is_none());
}

fn frame() -> DesktopFrame {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode(&[0; 12], 2, 2, image::ExtendedColorType::Rgb8).unwrap();
    DesktopFrame { width: 2, height: 2, cursor: Some((0.5, 0.2)), jpeg }
}

fn render(engine: &Arc<KvmEngine>, id: &str) {
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        v.displays[0].frame = Some(Arc::new(frame()));
        v.displays[0].seq = 1;
    }
    assert!(!engine.confirm_frame("expired", 1));
    assert!(!engine.confirm_frame(id, 2));
    assert!(engine.confirm_frame(id, 1));
    assert!(!engine.confirm_frame(id, 1));
    assert!(!engine.prepare_view(&mut engine.inner.write(), "win", Edge::Left));
    assert!(engine.window_ready(id));
}

#[tokio::test]
async fn cancelled_request_or_old_socket_cannot_activate_replacement() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let mut rx = configure(&engine);
    let (old, key) = request(&engine);
    assert!(!engine.window_ready(&old));
    engine.inner.write().cancel_pending(None);
    assert_eq!(rx.try_recv().unwrap(), ControlMessage::DesktopStream(Some(key)));
    assert_eq!(rx.try_recv().unwrap(), ControlMessage::DesktopStream(None));
    let (current, _) = request(&engine);
    engine.end_view(key);
    engine.dismiss_view(&old);
    assert!(!engine.confirm_frame(&old, 1));
    engine.report_peer_status("win", DesktopStatus::Paused, &mpsc::channel(1).0);
    assert_eq!(engine.viewer_active(&current), Some(false));
    render(&engine, &current);
    let tx = {
        let mut g = engine.inner.write();
        assert!(engine.prepare_view(&mut g, "win", Edge::Left));
        g.active_target = ActiveTarget::Remote {
            device_id: "win".into(), device_name: "work".into(), os: OsKind::Windows,
            screen: ScreenInfo::default(), cursor_x: 100, cursor_y: 200,
        };
        g.peers["win"].control_tx.clone()
    };
    engine.report_peer_status("win", DesktopStatus::NeedsConsent, &tx);
    let mut g = engine.inner.write();
    assert!(g.viewer.is_none());
    assert!(matches!(g.active_target, ActiveTarget::Local));
    assert!(!engine.prepare_view(&mut g, "win", Edge::Left));
    assert!(engine.prepare_view(&mut g, "mac", Edge::Right));
}

#[tokio::test]
async fn timeout_legacy_peer_and_invalid_output_leave_local_in_control() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let _rx = configure(&engine);
    let (id, _) = request(&engine);
    engine.inner.write().viewer.as_mut().unwrap().started -= Duration::from_secs(10);
    assert!(engine.expire_view());
    assert!(!engine.window_ready(&id));
    assert_eq!(engine.inner.read().blocked_edge, Some(Edge::Left));
    route(&engine, CapturedEvent::LocalMouseMove { x: 0, y: 270 });
    assert!(engine.inner.read().viewer.is_none());
    route(&engine, CapturedEvent::LocalMouseMove { x: 240, y: 270 });
    assert_eq!(engine.inner.read().blocked_edge, None);
    engine.last_switch_ms.store(0, Ordering::Release);
    let _mac = configure_mac(&engine);
    route(&engine, CapturedEvent::LocalMouseMove { x: 0, y: 270 });
    assert!(engine.inner.read().viewer.is_some());
    engine.inner.write().close_view();
    let mut g = engine.inner.write();
    g.peers.get_mut("win").unwrap().desktop_capable = false;
    assert!(!engine.prepare_view(&mut g, "win", Edge::Left));
    assert!(g.viewer.is_none());
    let mut screen = ScreenInfo::default();
    screen.monitors[0].height = 0;
    assert!(!desktop::valid_screen(&screen));
    screen.monitors.clear();
    assert!(!desktop::valid_screen(&screen));
    let mut data = frame();
    assert!(desktop::valid_frame(&data));
    data.cursor = Some((f32::NAN, -0.5));
    assert!(!desktop::valid_frame(&data));
    data.cursor = None;
    data.width = 9000;
    assert!(!desktop::valid_frame(&data));
}

#[tokio::test]
async fn invalid_profile_and_failed_persist_keep_the_previous_mode() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let _rx = configure(&engine);
    let normal = PeerProfile::default();
    assert!(engine.update_peer_profile(" ".into(), normal.clone()).await.is_err());
    let invalid = PeerProfile { sensitivity: -1.0, ..normal.clone() };
    assert!(engine.update_peer_profile("win".into(), invalid).await.is_err());
    std::fs::remove_file(&engine.config_file).unwrap();
    std::fs::create_dir(&engine.config_file).unwrap();
    assert!(engine.update_peer_profile("win".into(), normal).await.is_err());
    assert!(engine.inner.read().headless("win"));
}

#[tokio::test]
async fn encrypted_video_rejects_wrong_request_before_accepting_valid_frame() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = TempDir::new().unwrap();
        let engine = isolated_engine(&dir);
        let _rx = configure(&engine);
        engine.set_desktop_viewer_caps(true, 2560, 1440, 60);
        let (id, key) = request(&engine);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (local, screen, pin) = engine.local_identity();
        let peer = engine.inner.read().peers["win"].identity.clone();
        for valid in [false, true] {
            let accept = async {
                let (stream, addr) = listener.accept().await.unwrap();
                accept_handshake(stream, addr, local.clone(), screen.clone(), &pin).await.unwrap()
            };
            let connect = connect_handshake(&address, ChannelKind::Desktop, peer.clone(), screen.clone(), &pin);
            let (server, client) = tokio::join!(accept, connect);
            let mut client = client.unwrap();
            assert!(server.desktop_capable && client.desktop_capable);
            assert!(server.desktop_v2_capable && client.desktop_v2_capable);
            let server_v3 = server.desktop_v3_capable;
            let receiver = engine.clone();
            let task = tokio::spawn(async move { receiver.receive_desktop(server).await });
            let request_key = if valid { key } else { [0; 32] };
            let proof = compute_auth_proof(&request_key, &client.binding, "", b"desktop-sender");
            client.writer.send(&proof).await.unwrap();
            let reply = client.reader.recv::<[u8; 32]>().await;
            if valid {
                let expected = compute_auth_proof(&key, &client.binding, "", b"desktop-receiver");
                verify_auth_proof(&expected, &reply.unwrap()).unwrap();
                // Host immediately sends negotiated stream caps on Desktop v2.
                let cfg = client.reader.recv::<DesktopStreamConfig>().await.unwrap();
                assert!(cfg.supports_h264);
                assert_eq!((cfg.max_width, cfg.max_height, cfg.target_fps), (2560, 1440, 60));

                // 1. Send an H.264 IDR keyframe and verify full-duplex Ack + viewer queue delivery.
                let h264_key = DesktopPacket::H264 {
                    seq: 1,
                    width: 2560,
                    height: 1440,
                    timestamp_us: 0,
                    is_keyframe: true,
                    cursor: Some((0.5, 0.25)),
                    data: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x33, 0, 0, 0, 1, 0x65, 0x88],
                };
                client.writer.send(&h264_key).await.unwrap();
                assert_eq!(
                    client.reader.recv::<DesktopFeedback>().await.unwrap(),
                    DesktopFeedback::Ack { seq: 1 }
                );
                let pkt1 = engine.wait_desktop_packet(&id, 0, 0, false).await.unwrap();
                assert_eq!(pkt1.seq, 1);
                assert!(matches!(
                    pkt1.kind,
                    ViewerPacketKind::H264 {
                        width: 2560,
                        height: 1440,
                        is_keyframe: true,
                        ..
                    }
                ));

                // 2. Request a keyframe from the viewer -> Client receives RequestKeyFrame upstream!
                let eng_c = engine.clone();
                let id_c = id.clone();
                let waiter = tokio::spawn(async move {
                    eng_c.wait_desktop_packet(&id_c, 1, 1, true).await
                });
                assert_eq!(
                    client.reader.recv::<DesktopFeedback>().await.unwrap(),
                    DesktopFeedback::RequestKeyFrame
                );

                // 3. Send sharp 4:4:4 still refresh JPEG after confirming keyframe 1.
                let f = frame();
                let still = DesktopPacket::Jpeg {
                    seq: 2,
                    width: f.width,
                    height: f.height,
                    is_still_refresh: true,
                    cursor: f.cursor,
                    data: f.jpeg,
                };
                client.writer.send(&still).await.unwrap();
                assert_eq!(
                    client.reader.recv::<DesktopFeedback>().await.unwrap(),
                    DesktopFeedback::Ack { seq: 2 }
                );
                let pkt2 = waiter.await.unwrap().unwrap();
                assert!(matches!(
                    pkt2.kind,
                    ViewerPacketKind::Jpeg {
                        is_still_refresh: true,
                        ..
                    }
                ));

                // 4. Send a Desktop v3 lossless PNG dirty-rect Patch and verify validation + delivery.
                assert!(server_v3 && client.desktop_v3_capable);
                let mut png_bytes = Vec::new();
                image::codecs::png::PngEncoder::new(&mut png_bytes)
                    .write_image(&[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120], 2, 2, image::ExtendedColorType::Rgb8)
                    .unwrap();
                let patch = DesktopPacket::Patch {
                    seq: 3,
                    frame_w: 2560,
                    frame_h: 1440,
                    x: 100,
                    y: 200,
                    width: 2,
                    height: 2,
                    is_png: true,
                    cursor: Some((0.5, 0.25)),
                    data: png_bytes,
                };
                client.writer.send(&patch).await.unwrap();
                assert_eq!(
                    client.reader.recv::<DesktopFeedback>().await.unwrap(),
                    DesktopFeedback::Ack { seq: 3 }
                );
                let pkt3 = engine.wait_desktop_packet(&id, 2, 2, false).await.unwrap();
                assert!(matches!(
                    pkt3.kind,
                    ViewerPacketKind::Patch {
                        frame_w: 2560,
                        frame_h: 1440,
                        x: 100,
                        y: 200,
                        width: 2,
                        height: 2,
                        is_png: true,
                        ..
                    }
                ));

                // 5. Send a Desktop v4 OS cursor shape (I-beam Text) and verify Ack + shape state update.
                assert!(client.desktop_v4_capable);
                client
                    .writer
                    .send(&DesktopPacket::CursorShape {
                        seq: 4,
                        shape: DesktopCursorShape::Text,
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    client.reader.recv::<DesktopFeedback>().await.unwrap(),
                    DesktopFeedback::Ack { seq: 4 }
                );
                assert_eq!(*engine.desktop_cursor_shape.read(), DesktopCursorShape::Text);
            } else {
                assert!(reply.is_err());
                assert_eq!(engine.viewer_active(&id), Some(false));
            }
            drop(client);
            task.await.unwrap();
        }
        assert!(engine.inner.read().viewer.is_none());
    }).await.unwrap();
}

#[tokio::test]
async fn legacy_v1_peer_still_works_seamlessly_when_v2_not_advertised() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = TempDir::new().unwrap();
        let engine = isolated_engine(&dir);
        let _rx = configure(&engine);
        let (id, key) = request(&engine);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (local, screen, pin) = engine.local_identity();
        let peer = engine.inner.read().peers["win"].identity.clone();

        let accept = async {
            let (stream, addr) = listener.accept().await.unwrap();
            let mut conn = accept_handshake(stream, addr, local.clone(), screen.clone(), &pin)
                .await
                .unwrap();
            conn.desktop_v2_capable = false;
            conn
        };
        let connect = connect_handshake(&address, ChannelKind::Desktop, peer, screen.clone(), &pin);
        let (server, client) = tokio::join!(accept, connect);
        let mut client = client.unwrap();
        let receiver = engine.clone();
        let task = tokio::spawn(async move { receiver.receive_desktop(server).await });
        let proof = compute_auth_proof(&key, &client.binding, "", b"desktop-sender");
        client.writer.send(&proof).await.unwrap();
        let reply = client.reader.recv::<[u8; 32]>().await.unwrap();
        let expected = compute_auth_proof(&key, &client.binding, "", b"desktop-receiver");
        verify_auth_proof(&expected, &reply).unwrap();
        client.writer.send(&frame()).await.unwrap();
        client.reader.recv::<()>().await.unwrap();
        assert!(engine.next_desktop_frame(&id, 0).is_some());
        drop(client);
        task.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn headless_mouse_sends_absolute_coords_and_never_bounces_to_delayed_frame_cursor() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let mut rx = configure(&engine);
    let _mac = configure_mac(&engine);
    let left = || CapturedEvent::LocalMouseMove { x: 0, y: 270 };
    route(&engine, left());
    let id = engine.inner.read().viewer.as_ref().unwrap().id.clone();
    render(&engine, &id);
    route(&engine, left());
    // Drain DesktopStream + Enter + TopologySync emitted on entry
    while rx.try_recv().is_ok() {}

    // Move cursor inside the headless desktop (left into screen: dx = -120, dy = 40)
    route(
        &engine,
        CapturedEvent::RemoteInput(InputEvent::MouseMoveRel { dx: -120, dy: 40 }),
    );
    let sent = rx.try_recv().expect("headless mode must send MouseMoveAbs over TCP");
    let (sent_nx, sent_ny) = match sent {
        ControlMessage::Input(InputEvent::MouseMoveAbs { norm_x, norm_y }) => (norm_x, norm_y),
        other => panic!("expected MouseMoveAbs, got {other:?}"),
    };

    // Even if a delayed video frame arrives much later carrying an outdated cursor (0.1, 0.1),
    // the Host's authoritative absolute cursor must NOT bounce back to the stale value!
    engine.desktop_cursor_ms.store(1, Ordering::Release); // simulate > 80ms idle
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        let mut stale = frame();
        stale.cursor = Some((0.1, 0.1));
        v.displays[0].push_v1_frame(Arc::new(stale));
    }
    let pkt = engine.wait_desktop_packet(&id, 1, 0, false).await.unwrap();
    let (cur_x, cur_y) = pkt.cursor.expect("cursor present");
    assert!(
        (cur_x - sent_nx).abs() < 1e-4 && (cur_y - sent_ny).abs() < 1e-4,
        "cursor bounced to stale frame cursor ({cur_x},{cur_y}) instead of staying at ({sent_nx},{sent_ny})"
    );
}

#[tokio::test]
async fn event_driven_viewer_frame_state_and_cursor_wake_without_polling() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let dir = TempDir::new().unwrap();
        let engine = isolated_engine(&dir);
        let _rx = configure(&engine);

        // Warm window waiter wakes immediately when a new session begins.
        let eng_sess = engine.clone();
        let wait_sess = tokio::spawn(async move { eng_sess.wait_desktop_session("").await });
        tokio::task::yield_now().await;
        let (id, _) = request(&engine);
        assert_eq!(wait_sess.await.unwrap().as_deref(), Some(id.as_str()));

        // Frame waiter & state waiter wake immediately on frame arrival and inline confirm.
        let eng_frame = engine.clone();
        let id_f = id.clone();
        let wait_f1 = tokio::spawn(async move { eng_frame.wait_desktop_frame_raw(&id_f, 0, 0).await });

        let eng_state = engine.clone();
        let id_s = id.clone();
        let wait_painted = tokio::spawn(async move { eng_state.wait_viewer_state(&id_s, false).await });
        tokio::task::yield_now().await;

        let notify = {
            let mut g = engine.inner.write();
            let v = g.viewer.as_mut().unwrap();
            v.displays[0].seq = 1;
            v.displays[0].frame = Some(Arc::new(frame()));
            v.displays[0].received = Instant::now();
            Arc::clone(&v.displays[0].frame_notify)
        };
        notify.notify_waiters();

        let (seq1, f1, cur1) = wait_f1.await.unwrap().unwrap();
        assert_eq!(seq1, 1);
        assert_eq!(f1.width, 2);
        assert_eq!(cur1, Some((0.5, 0.2)));

        // Calling wait_desktop_frame_raw with rendered=1 confirms frame 1 inline and wakes wait_viewer_state!
        let eng_frame2 = engine.clone();
        let id_f2 = id.clone();
        let wait_f2 = tokio::spawn(async move { eng_frame2.wait_desktop_frame_raw(&id_f2, 1, 1).await });
        assert_eq!(wait_painted.await.unwrap(), Some(true));
        assert!(engine.window_ready(&id));
        assert!(engine.prepare_view(&mut engine.inner.write(), "win", Edge::Left));

        // Live cursor wakes immediately during Active phase.
        let eng_cur = engine.clone();
        let id_c = id.clone();
        let wait_cur = tokio::spawn(async move { eng_cur.wait_desktop_cursor(&id_c, 0).await });
        tokio::task::yield_now().await;
        engine.update_desktop_cursor(0.75, 0.25);
        let (cseq, cx, cy) = wait_cur.await.unwrap().unwrap();
        assert!(cseq >= 1);
        assert!((cx - 0.75).abs() < 1e-5 && (cy - 0.25).abs() < 1e-5);

        // Closing the view immediately wakes & terminates pending waiters.
        engine.inner.write().close_view();
        assert!(wait_f2.await.unwrap().is_err());
        assert!(!engine.desktop_viewer_active.load(Ordering::Acquire));
    })
    .await
    .unwrap();
}

struct NativeCaptureMock {
    clip: parking_lot::Mutex<Option<(i32, i32, i32, i32)>>,
    clip_applied: parking_lot::Mutex<Option<bool>>,
    entry: parking_lot::Mutex<Option<(i32, i32)>>,
    exited: AtomicBool,
}

impl NativeCaptureMock {
    fn new() -> Self {
        Self {
            clip: parking_lot::Mutex::new(None),
            clip_applied: parking_lot::Mutex::new(None),
            entry: parking_lot::Mutex::new(None),
            exited: AtomicBool::new(false),
        }
    }
}

impl InputCaptureHandle for NativeCaptureMock {
    fn left_button_down(&self) -> bool {
        false
    }
    fn enter_remote_mode(&self, _: i32, _: i32) {
        panic!("Windows native-cursor headless mode should not fall back to enter_remote_mode");
    }
    fn enter_headless_native_cursor(
        &self,
        entry_x: i32,
        entry_y: i32,
        clip_rect: (i32, i32, i32, i32),
    ) -> bool {
        self.enter_headless_native_cursor_ex(entry_x, entry_y, clip_rect, true)
    }
    fn enter_headless_native_cursor_ex(
        &self,
        entry_x: i32,
        entry_y: i32,
        outer_bounds: (i32, i32, i32, i32),
        apply_clip: bool,
    ) -> bool {
        *self.entry.lock() = Some((entry_x, entry_y));
        *self.clip.lock() = Some(outer_bounds);
        *self.clip_applied.lock() = Some(apply_clip);
        true
    }
    fn exit_remote_mode(&self, _: i32, _: i32) {
        self.exited.store(true, Ordering::Release);
    }
    fn is_remote_captured(&self) -> bool {
        self.clip.lock().is_some() && !self.exited.load(Ordering::Acquire)
    }
    fn stop(&self) {}
}

#[tokio::test]
async fn native_hardware_cursor_mode_maps_content_rect_syncs_shapes_and_exits_on_edge_push() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let mut rx = configure(&engine);
    let _mac = configure_mac(&engine);

    // Host ultrawide 3440x1440 (21:9) viewing a 1920x1080 (16:9) workstation -> centered 2560x1440.
    {
        let mut g = engine.inner.write();
        let ultrawide = ScreenInfo {
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: 3440,
            virtual_height: 1440,
            monitors: vec![crosslink_protocol::MonitorRect {
                x: 0,
                y: 0,
                width: 3440,
                height: 1440,
                scale_factor: 1.0,
                is_primary: true,
            }],
        };
        g.local_screen = ultrawide.clone();
        g.topology.update_host_screen(ultrawide);
        g.config.corner_dead_zone_px = 40;
    }

    let mock = Arc::new(NativeCaptureMock::new());
    struct MockWrapper(Arc<NativeCaptureMock>);
    impl InputCaptureHandle for MockWrapper {
        fn left_button_down(&self) -> bool {
            self.0.left_button_down()
        }
        fn enter_remote_mode(&self, x: i32, y: i32) {
            self.0.enter_remote_mode(x, y);
        }
        fn enter_headless_native_cursor(
            &self,
            ex: i32,
            ey: i32,
            rect: (i32, i32, i32, i32),
        ) -> bool {
            self.0.enter_headless_native_cursor(ex, ey, rect)
        }
        fn enter_headless_native_cursor_ex(
            &self,
            ex: i32,
            ey: i32,
            rect: (i32, i32, i32, i32),
            apply_clip: bool,
        ) -> bool {
            self.0
                .enter_headless_native_cursor_ex(ex, ey, rect, apply_clip)
        }
        fn exit_remote_mode(&self, x: i32, y: i32) {
            self.0.exit_remote_mode(x, y);
        }
        fn is_remote_captured(&self) -> bool {
            self.0.is_remote_captured()
        }
        fn stop(&self) {
            self.0.stop();
        }
    }
    let cap: Arc<Box<dyn InputCaptureHandle>> = Arc::new(Box::new(MockWrapper(mock.clone())));
    let mut hot_remote = None;
    let mut before = Instant::now() - Duration::from_secs(5);
    let rt = tokio::runtime::Handle::current();

    // Step 1: Request headless stream at Host's left edge.
    engine.process_host_captured_event(
        CapturedEvent::LocalMouseMove { x: 0, y: 720 },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    let id = engine.inner.read().viewer.as_ref().unwrap().id.clone();
    render(&engine, &id);

    // Step 2: Enter headless mode -> native hardware cursor activates inside centered 2560x1440 rect!
    engine.process_host_captured_event(
        CapturedEvent::LocalMouseMove { x: 0, y: 720 },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert!(engine.desktop_native_cursor.load(Ordering::Acquire));
    assert_eq!(*mock.clip.lock(), Some((440, 0, 3000, 1440)));
    let (ex, ey) = mock.entry.lock().expect("entry coords set");
    assert!((2990..=2999).contains(&ex));
    assert!((700..=740).contains(&ey));
    while rx.try_recv().is_ok() {}

    // Initial cursor state immediately reports native_cursor=true + Default shape.
    let init = engine.wait_desktop_cursor_state(&id, 0).await.unwrap();
    assert!(init.native_cursor);
    assert_eq!(init.shape, DesktopCursorShape::Default);

    // Step 3: Native hardware cursor move to center (1720, 720) maps to ~(0.5, 0.5) MouseMoveAbs.
    engine.last_switch_ms.store(0, Ordering::Release);
    before = Instant::now() - Duration::from_secs(5);
    engine.process_host_captured_event(
        CapturedEvent::HeadlessNativeMove {
            x: 1720,
            y: 720,
            push_x: 0,
            push_y: 0,
        },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    match rx.try_recv().expect("MouseMoveAbs forwarded") {
        ControlMessage::Input(InputEvent::MouseMoveAbs { norm_x, norm_y }) => {
            assert!((norm_x - 0.5).abs() < 0.01, "norm_x={norm_x}");
            assert!((norm_y - 0.5).abs() < 0.01, "norm_y={norm_y}");
        }
        other => panic!("expected MouseMoveAbs, got {other:?}"),
    }

    // Step 4: Remote Windows cursor changes to I-beam Text -> immediately wakes viewer with Text shape!
    let eng_c = engine.clone();
    let id_c = id.clone();
    let wait_shape = tokio::spawn(async move {
        eng_c.wait_desktop_cursor_state(&id_c, init.seq).await
    });
    tokio::task::yield_now().await;
    engine.update_desktop_cursor_shape(DesktopCursorShape::Text);
    let shape_upd = tokio::time::timeout(Duration::from_secs(1), wait_shape)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(shape_upd.native_cursor);
    assert_eq!(shape_upd.shape, DesktopCursorShape::Text);

    // Step 5: Pushing against the top-right corner dead-zone (clicking close X) must NOT exit!
    engine.process_host_captured_event(
        CapturedEvent::HeadlessNativeMove {
            x: 2999,
            y: 12,
            push_x: 32,
            push_y: 0,
        },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert!(matches!(
        engine.inner.read().active_target,
        ActiveTarget::Remote { .. }
    ));
    assert!(!mock.exited.load(Ordering::Acquire));

    // Step 6: Pushing right across the right edge in the middle band exits cleanly back to Host!
    engine.process_host_captured_event(
        CapturedEvent::HeadlessNativeMove {
            x: 2999,
            y: 720,
            push_x: 24,
            push_y: 0,
        },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert!(matches!(engine.inner.read().active_target, ActiveTarget::Local));
    assert!(engine.inner.read().viewer.is_none());
    assert!(mock.exited.load(Ordering::Acquire));
    assert!(!engine.desktop_native_cursor.load(Ordering::Acquire));
    let mut saw_leave = false;
    while let Ok(m) = rx.try_recv() {
        saw_leave |= m == ControlMessage::Leave;
    }
    assert!(saw_leave);
}

#[tokio::test]
async fn elevated_foreground_blocked_emits_uipi_toast_and_screen_changed_refreshes_bounds() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let _rx = configure_mac(&engine);
    let mut events = engine.subscribe();

    route(&engine, CapturedEvent::ElevatedForegroundBlocked);

    let mut saw_uipi_toast = false;
    while let Ok(ev) = events.try_recv() {
        if let EngineEvent::OverlayEffect(OverlayEffectEvent::HandoffToast { kind, .. }) = ev {
            if kind.contains("UIPI") {
                saw_uipi_toast = true;
            }
        }
    }
    assert!(saw_uipi_toast);

    // Force a stale local screen geometry and verify ScreenChanged refreshes it cleanly without deadlock.
    engine.inner.write().local_screen = ScreenInfo {
        virtual_x: 0,
        virtual_y: 0,
        virtual_width: 123,
        virtual_height: 456,
        monitors: vec![],
    };
    route(&engine, CapturedEvent::ScreenChanged);
    assert_ne!(engine.inner.read().local_screen.virtual_width, 123);
}

#[test]
fn valid_screen_supports_multi_monitor_and_rejects_mismatched_union() {
    let dual_neg = ScreenInfo {
        virtual_x: -1920,
        virtual_y: 0,
        virtual_width: 3840,
        virtual_height: 1080,
        monitors: vec![
            MonitorRect {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: false,
            },
            MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
        ],
    };
    assert!(desktop::valid_screen(&dual_neg));

    // Mismatched virtual_width must be rejected.
    let mut bad_union = dual_neg.clone();
    bad_union.virtual_width = 1920;
    assert!(!desktop::valid_screen(&bad_union));

    // Missing primary must be rejected.
    let mut no_primary = dual_neg.clone();
    no_primary.monitors[1].is_primary = false;
    assert!(!desktop::valid_screen(&no_primary));

    // More than 4 displays must be rejected.
    let five = ScreenInfo {
        virtual_x: 0,
        virtual_y: 0,
        virtual_width: 5 * 1920,
        virtual_height: 1080,
        monitors: (0..5)
            .map(|i| MonitorRect {
                x: i * 1920,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: i == 0,
            })
            .collect(),
    };
    assert!(!desktop::valid_screen(&five));
}

#[tokio::test]
async fn dual_monitor_headless_v5_piecewise_cursor_l_shape_and_corner_dead_zone() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let mut rx = configure(&engine);
    let _mac = configure_mac(&engine);
    let mut events = engine.subscribe();

    // Host: L-shaped dual monitors (1920x1080 left + 2560x1440 right).
    // Headless Windows workstation: dual 1920x1080 extended displays.
    let host_dual = ScreenInfo {
        virtual_x: 0,
        virtual_y: 0,
        virtual_width: 4480,
        virtual_height: 1440,
        monitors: vec![
            MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                width: 2560,
                height: 1440,
                scale_factor: 1.0,
                is_primary: false,
            },
        ],
    };
    let remote_dual = ScreenInfo {
        virtual_x: 0,
        virtual_y: 0,
        virtual_width: 3840,
        virtual_height: 1080,
        monitors: vec![
            MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: false,
            },
        ],
    };

    // First verify equal-height aligned layout enables ClipCursor (`apply_clip == true`),
    // while L-shaped layout disables ClipCursor (`apply_clip == false`).
    let aligned_pairs = vec![
        (remote_dual.monitors[0].clone(), remote_dual.monitors[0].clone()),
        (remote_dual.monitors[1].clone(), remote_dual.monitors[1].clone()),
    ];
    let aligned_layout =
        compute_headless_native_layout(&remote_dual, &remote_dual, Some(&aligned_pairs));
    assert!(aligned_layout.apply_clip);
    assert_eq!(aligned_layout.outer_bounds, (0, 0, 3840, 1080));

    {
        let mut g = engine.inner.write();
        g.local_screen = host_dual.clone();
        g.topology.update_host_screen(host_dual.clone());
        g.topology
            .upsert_client("win".into(), remote_dual.clone(), Some(GridPos { x: -1, y: 0 }));
        let win = g.peers.get_mut("win").unwrap();
        win.screen = remote_dual.clone();
        win.desktop_v5_capable = true;
        g.config.corner_dead_zone_px = 40;
    }

    let mock = Arc::new(NativeCaptureMock::new());
    struct DualMock(Arc<NativeCaptureMock>);
    impl InputCaptureHandle for DualMock {
        fn left_button_down(&self) -> bool {
            false
        }
        fn enter_remote_mode(&self, x: i32, y: i32) {
            self.0.enter_remote_mode(x, y);
        }
        fn enter_headless_native_cursor(
            &self,
            ex: i32,
            ey: i32,
            rect: (i32, i32, i32, i32),
        ) -> bool {
            self.0.enter_headless_native_cursor(ex, ey, rect)
        }
        fn enter_headless_native_cursor_ex(
            &self,
            ex: i32,
            ey: i32,
            rect: (i32, i32, i32, i32),
            apply_clip: bool,
        ) -> bool {
            self.0
                .enter_headless_native_cursor_ex(ex, ey, rect, apply_clip)
        }
        fn exit_remote_mode(&self, x: i32, y: i32) {
            self.0.exit_remote_mode(x, y);
        }
        fn is_remote_captured(&self) -> bool {
            self.0.is_remote_captured()
        }
        fn stop(&self) {}
    }
    let cap: Arc<Box<dyn InputCaptureHandle>> = Arc::new(Box::new(DualMock(mock.clone())));
    let mut hot_remote = None;
    let mut before = Instant::now() - Duration::from_secs(5);
    let rt = tokio::runtime::Handle::current();

    // Step 1: Touch Host's left edge -> triggers DesktopStreamMulti { count: 2 } + OpenDesktop with 2 monitors!
    engine.process_host_captured_event(
        CapturedEvent::LocalMouseMove { x: 0, y: 540 },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    match rx.try_recv().expect("DesktopStreamMulti sent") {
        ControlMessage::DesktopStreamMulti { count, .. } => assert_eq!(count, 2),
        other => panic!("expected DesktopStreamMulti, got {other:?}"),
    }
    let mut opened_monitors = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let EngineEvent::UiAction(UiActionEvent::OpenDesktop { monitors, .. }) = ev {
            opened_monitors = monitors;
        }
    }
    assert_eq!(opened_monitors.len(), 2);
    assert_eq!(opened_monitors[0].width, 1920);
    assert_eq!(opened_monitors[1].width, 2560);

    let id = engine.inner.read().viewer.as_ref().unwrap().id.clone();

    // Step 2: Confirm display 0 ONLY -> must remain Waiting until display 1 ALSO paints!
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        v.displays[0].frame = Some(Arc::new(frame()));
        v.displays[0].seq = 1;
        v.displays[1].frame = Some(Arc::new(frame()));
        v.displays[1].seq = 1;
    }
    assert!(engine.confirm_frame_for(&id, 0, 1));
    assert_eq!(engine.viewer_active(&id), Some(false));
    assert!(!engine.window_ready(&id));

    assert!(engine.confirm_frame_for(&id, 1, 1));
    assert_eq!(engine.viewer_active(&id), Some(true));
    assert!(engine.window_ready(&id));

    // Step 3: Enter dual headless native cursor mode.
    engine.process_host_captured_event(
        CapturedEvent::LocalMouseMove { x: 0, y: 540 },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert!(engine.desktop_native_cursor.load(Ordering::Acquire));
    assert_eq!(*mock.clip.lock(), Some((0, 0, 4480, 1440)));
    assert_eq!(*mock.clip_applied.lock(), Some(false));
    let (ex, ey) = mock.entry.lock().expect("entry coords");
    // Entry is on right edge of Host M1 (4480 wide, 1440 tall), never in an empty notch!
    assert!((4470..=4479).contains(&ex));
    assert!((0..1440).contains(&ey));
    while rx.try_recv().is_ok() {}

    // Step 4: Verify piecewise linear cursor mapping across the mismatched seam with ZERO offset!
    engine.last_switch_ms.store(0, Ordering::Release);
    let mut check_point = |hx: i32, hy: i32, expected_nx: f32, expected_ny: f32, hot: &mut Option<HotRemoteState>, rx: &mut mpsc::Receiver<ControlMessage>| {
        engine.process_host_captured_event(
            CapturedEvent::HeadlessNativeMove {
                x: hx,
                y: hy,
                push_x: 0,
                push_y: 0,
            },
            &cap,
            &mut None,
            &mut 0,
            &mut (0, 0),
            &mut (Instant::now(), false),
            &mut before,
            hot,
            &rt,
        );
        match rx.try_recv().expect("MouseMoveAbs sent") {
            ControlMessage::Input(InputEvent::MouseMoveAbs { norm_x, norm_y }) => {
                assert!(
                    (norm_x - expected_nx).abs() < 0.005 && (norm_y - expected_ny).abs() < 0.005,
                    "host=({hx},{hy}) -> got ({norm_x:.4},{norm_y:.4}), expected ({expected_nx:.4},{expected_ny:.4})"
                );
            }
            other => panic!("expected MouseMoveAbs, got {other:?}"),
        }
    };
    // Center of Host M0 (960, 540) -> Center of Remote R0 (0.25, 0.5)
    check_point(960, 540, 0.25, 0.5, &mut hot_remote, &mut rx);
    // Seam left pixel (1919, 540) -> Remote R0 right edge (~0.500)
    check_point(1919, 540, 1919.0 / 3839.0, 0.5, &mut hot_remote, &mut rx);
    // Seam right pixel (1920, 540) -> Remote R1 left edge (~0.500)
    check_point(1920, 540, 1920.0 / 3839.0, 540.0 / 1439.0, &mut hot_remote, &mut rx);
    // Center of Host M1 (1920 + 1280 = 3200, 720) -> Center of Remote R1 (0.75, 0.5)
    check_point(3200, 720, 0.75, 0.5, &mut hot_remote, &mut rx);

    // Step 5: Corner dead-zone at top-right of Host M1 (4479, 12) must NOT exit.
    engine.process_host_captured_event(
        CapturedEvent::HeadlessNativeMove {
            x: 4479,
            y: 12,
            push_x: 32,
            push_y: 0,
        },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert!(matches!(
        engine.inner.read().active_target,
        ActiveTarget::Remote { .. }
    ));

    // Step 6: Pushing right at mid-height of Host M1 (4479, 720) exits cleanly back to Host!
    engine.process_host_captured_event(
        CapturedEvent::HeadlessNativeMove {
            x: 4479,
            y: 720,
            push_x: 24,
            push_y: 0,
        },
        &cap,
        &mut None,
        &mut 0,
        &mut (0, 0),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert!(matches!(
        engine.inner.read().active_target,
        ActiveTarget::Local
    ));
    assert!(engine.inner.read().viewer.is_none());
    assert!(mock.exited.load(Ordering::Acquire));
}

#[tokio::test]
async fn dual_monitor_encrypted_v5_streams_authenticate_and_route_independently() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = TempDir::new().unwrap();
        let engine = isolated_engine(&dir);
        let _rx = configure(&engine);

        let dual = ScreenInfo {
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: 3840,
            virtual_height: 1080,
            monitors: vec![
                MonitorRect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    scale_factor: 1.0,
                    is_primary: true,
                },
                MonitorRect {
                    x: 1920,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    scale_factor: 1.0,
                    is_primary: false,
                },
            ],
        };
        {
            let mut g = engine.inner.write();
            g.local_screen = dual.clone();
            g.topology.update_host_screen(dual.clone());
            let win = g.peers.get_mut("win").unwrap();
            win.screen = dual.clone();
            win.desktop_v5_capable = true;
        }
        engine.set_desktop_viewer_caps_for(0, true, 1920, 1080, 60);
        engine.set_desktop_viewer_caps_for(1, true, 2560, 1440, 60);

        let (id, key) = request(&engine);
        assert_eq!(engine.inner.read().viewer.as_ref().unwrap().displays.len(), 2);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let (local, screen, pin) = engine.local_identity();
        let peer = engine.inner.read().peers["win"].identity.clone();

        // Connect display 0 and display 1 concurrently.
        let mut clients = Vec::new();
        let mut tasks = Vec::new();
        for disp_idx in 0..2usize {
            let accept = async {
                let (stream, addr) = listener.accept().await.unwrap();
                accept_handshake(stream, addr, local.clone(), screen.clone(), &pin)
                    .await
                    .unwrap()
            };
            let connect = connect_handshake(
                &address,
                ChannelKind::Desktop,
                peer.clone(),
                dual.clone(),
                &pin,
            );
            let (server, client) = tokio::join!(accept, connect);
            let mut client = client.unwrap();
            assert!(server.desktop_v5_capable && client.desktop_v5_capable);
            let receiver = engine.clone();
            let task = tokio::spawn(async move { receiver.receive_desktop(server).await });
            let (send_tag, recv_tag) = desktop::desktop_auth_tags(disp_idx);
            let proof = compute_auth_proof(&key, &client.binding, "", &send_tag);
            client.writer.send(&proof).await.unwrap();
            let reply = client.reader.recv::<[u8; 32]>().await.unwrap();
            let expected = compute_auth_proof(&key, &client.binding, "", &recv_tag);
            verify_auth_proof(&expected, &reply).unwrap();
            let cfg = client.reader.recv::<DesktopStreamConfig>().await.unwrap();
            if disp_idx == 0 {
                assert_eq!((cfg.max_width, cfg.max_height), (1920, 1080));
            } else {
                assert_eq!((cfg.max_width, cfg.max_height), (2560, 1440));
            }
            clients.push(client);
            tasks.push(task);
        }

        // Send distinct keyframes on display 0 (1920x1080) and display 1 (2560x1440) and verify
        // each routes exclusively to its own display queue.
        clients[0]
            .writer
            .send(&DesktopPacket::H264 {
                seq: 1,
                width: 1920,
                height: 1080,
                timestamp_us: 10,
                is_keyframe: true,
                cursor: None,
                data: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0, 0, 0, 1, 0x65, 0x88],
            })
            .await
            .unwrap();
        clients[1]
            .writer
            .send(&DesktopPacket::H264 {
                seq: 1,
                width: 2560,
                height: 1440,
                timestamp_us: 20,
                is_keyframe: true,
                cursor: None,
                data: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x33, 0, 0, 0, 1, 0x65, 0x88],
            })
            .await
            .unwrap();
        assert_eq!(
            clients[0].reader.recv::<DesktopFeedback>().await.unwrap(),
            DesktopFeedback::Ack { seq: 1 }
        );
        assert_eq!(
            clients[1].reader.recv::<DesktopFeedback>().await.unwrap(),
            DesktopFeedback::Ack { seq: 1 }
        );

        let p0 = engine
            .wait_desktop_packet_for(&id, 0, 0, 0, false)
            .await
            .unwrap();
        let p1 = engine
            .wait_desktop_packet_for(&id, 1, 0, 0, false)
            .await
            .unwrap();
        assert!(matches!(
            p0.kind,
            ViewerPacketKind::H264 {
                width: 1920,
                height: 1080,
                ..
            }
        ));
        assert!(matches!(
            p1.kind,
            ViewerPacketKind::H264 {
                width: 2560,
                height: 1440,
                ..
            }
        ));

        // Confirm both displays -> activate -> verify software-cursor per-display filtering:
        // cursor at global norm (0.75, 0.5) belongs to display 1 (local 0.5, 0.5) and is hidden on display 0!
        assert!(engine.confirm_frame_for(&id, 0, 1));
        assert!(engine.confirm_frame_for(&id, 1, 1));
        assert!(engine.window_ready(&id));
        assert!(engine.prepare_view(&mut engine.inner.write(), "win", Edge::Left));
        engine.update_desktop_cursor(0.75, 0.5);

        let c0 = engine.wait_desktop_cursor_state_for(&id, 0, 0).await.unwrap();
        let c1 = engine.wait_desktop_cursor_state_for(&id, 1, 0).await.unwrap();
        assert_eq!(c0.shape, DesktopCursorShape::Hidden);
        assert!(c0.x < 0.0);
        assert_eq!(c1.shape, DesktopCursorShape::Default);
        assert!((c1.x - 0.5).abs() < 0.01 && (c1.y - 0.5).abs() < 0.01);

        drop(clients);
        for task in tasks {
            task.await.unwrap();
        }
        assert!(engine.inner.read().viewer.is_none());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn desktop_auto_allow_persists_per_trusted_host_survives_restart_and_update_config() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let (status_tx, mut status_rx) = watch::channel(DesktopStatus::NeedsConsent);
    let real_outputs = crosslink_input::desktop_outputs();
    let has_real_outputs = !real_outputs.is_empty();
    let synthetic_screen = ScreenInfo::default();
    let synthetic_output = crosslink_input::DesktopOutput {
        id: "DISPLAY1".into(),
        monitor: synthetic_screen.monitors[0].clone(),
        virtual_display: true,
    };

    {
        let mut g = engine.inner.write();
        g.role = DeviceRole::Client;
        g.grant_id = "gen-1".into();
        g.client_connected_host = Some("Studio-PC".into());
        g.client_host_device_id = Some("trusted-host-id".into());
        g.sender.capable = true;
        g.sender.status = Some(status_tx);
        if has_real_outputs {
            g.local_screen = get_screen_info();
            g.sender.outputs = real_outputs;
        } else {
            g.local_screen = synthetic_screen;
            g.sender.outputs = vec![synthetic_output];
        }
    }

    // Stale generation must be rejected without mutating config.
    assert!(engine
        .set_desktop_auto_allow(true, "stale-gen".into())
        .await
        .is_err());
    assert!(!engine.snapshot().await.desktop_auto_allowed);

    // Enabling auto-allow persists trusted host ID and immediately activates current session.
    engine
        .set_desktop_auto_allow(true, "gen-1".into())
        .await
        .unwrap();
    let snap = engine.snapshot().await;
    assert!(snap.desktop_auto_allowed);
    assert!(snap.desktop_allowed);
    assert_eq!(*status_rx.borrow_and_update(), DesktopStatus::Ready);

    // Saving a stale Settings form must NEVER erase `desktop_auto_allow_hosts`.
    let mut stale_cfg = snap.config.clone();
    stale_cfg.desktop_auto_allow_hosts.clear();
    engine.update_config(stale_cfg).await.unwrap();
    assert!(engine
        .inner
        .read()
        .config
        .is_desktop_auto_allowed("trusted-host-id"));

    // Reloading a fresh engine from disk (simulating Windows reboot / app restart) preserves
    // auto-allow ONLY for the verified trusted host, never for unrelated hosts.
    let reloaded = isolated_engine(&dir);
    assert!(reloaded
        .inner
        .read()
        .config
        .is_desktop_auto_allowed("trusted-host-id"));
    assert!(!reloaded
        .inner
        .read()
        .config
        .is_desktop_auto_allowed("other-host-id"));

    // Disabling auto-allow removes the host and persists cleanly.
    engine
        .set_desktop_auto_allow(false, "gen-1".into())
        .await
        .unwrap();
    assert!(!engine.snapshot().await.desktop_auto_allowed);
    let reloaded_after_off = isolated_engine(&dir);
    assert!(!reloaded_after_off
        .inner
        .read()
        .config
        .is_desktop_auto_allowed("trusted-host-id"));
}

#[tokio::test]
async fn repeated_rendered_seq_during_keyframe_recovery_never_kills_live_session() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let dir = TempDir::new().unwrap();
        let engine = isolated_engine(&dir);
        let _rx = configure(&engine);
        let (id, _key) = request(&engine);

        let (fb_tx, mut fb_rx) = mpsc::channel(8);
        {
            let mut g = engine.inner.write();
            let v = g.viewer.as_mut().unwrap();
            v.displays[0].feedback_tx = Some(fb_tx);
            v.displays[0].push_v2_packet(DesktopPacket::H264 {
                seq: 1,
                width: 1920,
                height: 1080,
                timestamp_us: 0,
                is_keyframe: true,
                cursor: None,
                data: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0, 0, 0, 1, 0x65, 0x88],
            });
            v.displays[0].push_v2_packet(DesktopPacket::H264 {
                seq: 2,
                width: 1920,
                height: 1080,
                timestamp_us: 16_666,
                is_keyframe: false,
                cursor: None,
                data: vec![0, 0, 0, 1, 0x41, 0x9a],
            });
        }

        // Pull frame 1, then pull frame 2 confirming rendered=1.
        let p1 = engine.wait_desktop_packet(&id, 0, 0, false).await.unwrap();
        assert_eq!(p1.seq, 1);
        let p2 = engine.wait_desktop_packet(&id, 1, 1, false).await.unwrap();
        assert_eq!(p2.seq, 2);

        // Simulate WebView skipping frame 2 (e.g., decoder queue spike) and requesting an IDR while
        // re-sending rendered=1 (already confirmed!) -> must NOT terminate the stream!
        let eng_c = engine.clone();
        let id_c = id.clone();
        let waiter = tokio::spawn(async move {
            eng_c.wait_desktop_packet(&id_c, 2, 1, true).await
        });
        assert_eq!(fb_rx.recv().await, Some(DesktopFeedback::RequestKeyFrame));

        {
            let mut g = engine.inner.write();
            let v = g.viewer.as_mut().unwrap();
            v.displays[0].push_v2_packet(DesktopPacket::H264 {
                seq: 3,
                width: 1920,
                height: 1080,
                timestamp_us: 33_333,
                is_keyframe: true,
                cursor: None,
                data: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0, 0, 0, 1, 0x65, 0x88],
            });
            v.displays[0].frame_notify.notify_waiters();
        }
        let p3 = waiter.await.unwrap().unwrap();
        assert_eq!(p3.seq, 3);
        assert!(matches!(
            p3.kind,
            ViewerPacketKind::H264 {
                is_keyframe: true,
                ..
            }
        ));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn client_uipi_probe_gates_wire_message_by_capability_and_resets_after_clear() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let (tx, mut rx) = mpsc::channel(8);

    // Older Host (uipi_notice_capable = false): never sends new ControlMessage variant,
    // still logs locally so Client user sees the diagnostic warning.
    engine.client_host_uipi_capable.store(false, Ordering::Release);
    engine.handle_client_uipi_probe_result(&tx, true, 10_000);
    assert!(rx.try_recv().is_err());

    // Clear blocked state, enable capability -> next block sends InputBlockedByUipi immediately.
    engine.handle_client_uipi_probe_result(&tx, false, 10_500);
    engine.client_host_uipi_capable.store(true, Ordering::Release);
    engine.handle_client_uipi_probe_result(&tx, true, 11_000);
    assert_eq!(rx.try_recv().ok(), Some(ControlMessage::InputBlockedByUipi));

    // Continuous block within 8s cooldown -> throttled.
    engine.handle_client_uipi_probe_result(&tx, true, 15_000);
    assert!(rx.try_recv().is_err());

    // After 8s cooldown while still blocked -> notifies again.
    engine.handle_client_uipi_probe_result(&tx, true, 19_500);
    assert_eq!(rx.try_recv().ok(), Some(ControlMessage::InputBlockedByUipi));

    // Focus leaves elevated app then re-enters -> alerts immediately without waiting 8s.
    engine.handle_client_uipi_probe_result(&tx, false, 20_000);
    engine.handle_client_uipi_probe_result(&tx, true, 20_500);
    assert_eq!(rx.try_recv().ok(), Some(ControlMessage::InputBlockedByUipi));
}

#[tokio::test]
async fn host_emits_alert_overlay_when_focused_peer_reports_uipi_block() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let _rx = configure(&engine);
    let source = engine.inner.read().peers.get("win").unwrap().control_tx.clone();
    // Even if decorative overlay_effects_enabled is false, critical UIPI alert must still fire!
    engine.inner.write().config.overlay_effects_enabled = false;
    let mut events = engine.subscribe();

    // When focus is Local (not controlling "win"), ignore idle peer's UIPI notice.
    engine.dispatch_host_incoming_control(
        "win",
        "WorkPC",
        ControlMessage::InputBlockedByUipi,
        &source,
    );
    assert!(events.try_recv().is_err());

    // When Host focus is on "win", Host emits critical alert overlay toast.
    engine.inner.write().active_target = ActiveTarget::Remote {
        device_id: "win".into(),
        device_name: "WorkPC".into(),
        os: OsKind::Windows,
        screen: ScreenInfo::default(),
        cursor_x: 500,
        cursor_y: 500,
    };
    engine.dispatch_host_incoming_control(
        "win",
        "WorkPC",
        ControlMessage::InputBlockedByUipi,
        &source,
    );
    let mut saw_remote_uipi = false;
    while let Ok(ev) = events.try_recv() {
        if let EngineEvent::OverlayEffect(OverlayEffectEvent::HandoffToast {
            from_device,
            kind,
            preview,
        }) = ev
        {
            if from_device == "WorkPC" && kind.contains("管理员") && preview.contains("以管理员身份重启")
            {
                saw_remote_uipi = true;
            }
        }
    }
    assert!(saw_remote_uipi);
}

#[tokio::test]
async fn client_hotplug_syncs_extended_displays_and_preserves_consent() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let (ctrl_tx, _ctrl_rx) = mpsc::channel::<ControlMessage>(16);
    let (status_tx, mut status_rx) = watch::channel(DesktopStatus::NoDisplay);

    {
        let mut g = engine.inner.write();
        g.role = DeviceRole::Client;
        g.local_screen = ScreenInfo {
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: 1024,
            virtual_height: 768,
            monitors: Vec::new(),
        };
        g.client_host_device_id = Some("host-1".into());
        g.client_connected_host = Some("HostPC".into());
        g.client_control_tx = Some(ctrl_tx.clone());
        g.sender.capable = true;
        g.sender.status = Some(status_tx);
        g.sender.outputs.clear();
        g.sender.allowed = false;
    }

    let mon1 = MonitorRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale_factor: 1.0,
        is_primary: true,
    };
    let mon2 = MonitorRect {
        x: -1920,
        y: 0,
        width: 1920,
        height: 1080,
        scale_factor: 1.0,
        is_primary: false,
    };
    let out1 = crosslink_input::DesktopOutput {
        id: "vdd-0".into(),
        virtual_display: true,
        monitor: mon1.clone(),
    };
    let out2 = crosslink_input::DesktopOutput {
        id: "vdd-1".into(),
        virtual_display: true,
        monitor: mon2.clone(),
    };

    // 1) Hot-plug 1st virtual display while auto-allow is OFF -> NoDisplay transitions to NeedsConsent + ScreenUpdate!
    let outcome = {
        let mut g = engine.inner.write();
        desktop::apply_client_desktop_outputs(&mut g, "host-1", vec![out1.clone()], None)
    };
    assert!(outcome.changed);
    assert!(!outcome.auto_granted);
    assert_eq!(outcome.prev_status, DesktopStatus::NoDisplay);
    assert_eq!(outcome.next_status, DesktopStatus::NeedsConsent);
    assert_eq!(*status_rx.borrow_and_update(), DesktopStatus::NeedsConsent);
    assert_eq!(
        outcome.screen_update.as_ref().map(|(_, s)| s.monitors.len()),
        Some(1)
    );

    // 2) Grant consent -> Ready. Now hot-plug 2nd extended virtual display -> preserves Ready & syncs 2 monitors!
    {
        let mut g = engine.inner.write();
        g.sender.allowed = true;
        g.report_desktop().unwrap();
    }
    assert_eq!(*status_rx.borrow_and_update(), DesktopStatus::Ready);

    let outcome2 = {
        let mut g = engine.inner.write();
        desktop::apply_client_desktop_outputs(
            &mut g,
            "host-1",
            vec![out2.clone(), out1.clone()],
            None,
        )
    };
    assert!(outcome2.changed);
    assert_eq!(outcome2.new_monitor_count, 2);
    assert_eq!(outcome2.next_status, DesktopStatus::Ready);
    let (_, synced_screen) = outcome2.screen_update.expect("ScreenUpdate emitted for 2nd monitor");
    assert_eq!(synced_screen.monitors.len(), 2);
    assert_eq!(synced_screen.virtual_x, -1920);
    assert_eq!(synced_screen.virtual_width, 3840);
    assert!(desktop::valid_screen(&synced_screen));

    // 3) Manual revocation with auto_allowed ON must NOT be overwritten on next probe.
    {
        let mut g = engine.inner.write();
        g.config.set_desktop_auto_allowed("host-1", true);
        g.sender.allowed = false;
        g.report_desktop().unwrap();
    }
    let unchanged = {
        let mut g = engine.inner.write();
        desktop::apply_client_desktop_outputs(
            &mut g,
            "host-1",
            vec![out2.clone(), out1.clone()],
            None,
        )
    };
    assert!(!unchanged.changed);
    assert_eq!(engine.inner.read().desktop_status(), DesktopStatus::NeedsConsent);

    // 4) Losing all displays -> NoDisplay, then recovering with auto_allowed ON -> auto-grants Ready!
    let lost = {
        let mut g = engine.inner.write();
        desktop::apply_client_desktop_outputs(&mut g, "host-1", Vec::new(), None)
    };
    assert!(lost.changed);
    assert_eq!(lost.next_status, DesktopStatus::NoDisplay);

    let recovered = {
        let mut g = engine.inner.write();
        desktop::apply_client_desktop_outputs(&mut g, "host-1", vec![out2, out1], None)
    };
    assert!(recovered.changed);
    assert!(recovered.auto_granted);
    assert_eq!(recovered.next_status, DesktopStatus::Ready);
    assert_eq!(*status_rx.borrow_and_update(), DesktopStatus::Ready);
}

#[tokio::test]
async fn headless_block_diagnostics_report_specific_reasons() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let _rx = configure(&engine);

    {
        let mut g = engine.inner.write();
        g.peers.get_mut("win").unwrap().desktop_status = DesktopStatus::NoDisplay;
        let (kind, preview, status, ..) = KvmEngine::diagnose_headless_block(&g, "win");
        assert_eq!(kind, "未检测到显示输出");
        assert!(preview.contains("Virtual Display Driver"));
        assert_eq!(status, Some(DesktopStatus::NoDisplay));

        g.peers.get_mut("win").unwrap().desktop_status = DesktopStatus::NeedsConsent;
        let (kind, preview, status, ..) = KvmEngine::diagnose_headless_block(&g, "win");
        assert_eq!(kind, "等待工作机授权");
        assert!(preview.contains("允许本次桌面共享"));
        assert_eq!(status, Some(DesktopStatus::NeedsConsent));

        g.peers.get_mut("win").unwrap().desktop_status = DesktopStatus::Paused;
        let (kind, ..) = KvmEngine::diagnose_headless_block(&g, "win");
        assert_eq!(kind, "工作机已暂停");

        g.peers.get_mut("win").unwrap().desktop_status = DesktopStatus::Ready;
        g.peers.get_mut("win").unwrap().screen.virtual_width = 9999; // invalid mismatch
        let (kind, _, _, _, _, screen_ok) = KvmEngine::diagnose_headless_block(&g, "win");
        assert_eq!(kind, "显示参数异常");
        assert!(!screen_ok);
    }
}

#[tokio::test]
async fn dual_monitor_cold_boot_resets_refresh_timestamps_on_all_painted() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let _rx = configure(&engine);

    let dual = ScreenInfo {
        virtual_x: 0,
        virtual_y: 0,
        virtual_width: 3840,
        virtual_height: 1080,
        monitors: vec![
            MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: false,
            },
        ],
    };
    {
        let mut g = engine.inner.write();
        g.config.edge_switch_delay_ms = 0;
        g.config.fullscreen_guard_enabled = false;
        g.local_screen = dual.clone();
        g.topology.update_host_screen(dual.clone());
        let p = g.peers.get_mut("win").unwrap();
        p.desktop_v5_capable = true;
        p.screen = dual.clone();
        g.topology.update_client_screen("win", dual);
    }

    // Touch left edge to start 2-display viewer
    route(&engine, CapturedEvent::LocalMouseMove { x: 0, y: 500 });
    let id = engine.inner.read().viewer.as_ref().unwrap().id.clone();

    // Display 0 gets a frame & paints immediately; then ages >2s while display 1 cold-boots.
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        assert_eq!(v.displays.len(), 2);
        v.displays[0].push_v1_frame(Arc::new(DesktopFrame {
            width: 1920,
            height: 1080,
            cursor: None,
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xD9],
        }));
    }
    assert!(engine.confirm_frame_for(&id, 0, 1));
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        v.displays[0].refreshed = Instant::now() - Duration::from_secs(3);
    }

    // Display 1 arrives and paints -> Waiting -> Painted resets refreshed on ALL displays!
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        v.displays[1].push_v1_frame(Arc::new(DesktopFrame {
            width: 1920,
            height: 1080,
            cursor: None,
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xD9],
        }));
    }
    assert!(engine.confirm_frame_for(&id, 1, 1));
    assert!(engine.window_ready(&id), "window_ready must not expire after display 1 cold-boot");
}

#[tokio::test]
async fn single_screen_headless_shares_matching_left_or_right_host_monitor_and_glides_across_bezel() {
    use parking_lot::Mutex;
    struct SharedMock {
        clip: Mutex<Option<(i32, i32, i32, i32)>>,
        return_pos: Mutex<Option<(i32, i32)>>,
        captured: AtomicBool,
    }
    impl SharedMock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                clip: Mutex::new(None),
                return_pos: Mutex::new(None),
                captured: AtomicBool::new(false),
            })
        }
    }
    struct SharedCap(Arc<SharedMock>);
    impl InputCaptureHandle for SharedCap {
        fn enter_remote_mode(&self, _x: i32, _y: i32) {
            self.0.captured.store(true, Ordering::Release);
        }
        fn enter_headless_native_cursor(
            &self,
            _ex: i32,
            _ey: i32,
            rect: (i32, i32, i32, i32),
        ) -> bool {
            *self.0.clip.lock() = Some(rect);
            self.0.captured.store(true, Ordering::Release);
            true
        }
        fn enter_headless_native_cursor_ex(
            &self,
            ex: i32,
            ey: i32,
            rect: (i32, i32, i32, i32),
            _apply_clip: bool,
        ) -> bool {
            self.enter_headless_native_cursor(ex, ey, rect)
        }
        fn exit_remote_mode(&self, x: i32, y: i32) {
            *self.0.return_pos.lock() = Some((x, y));
            self.0.captured.store(false, Ordering::Release);
        }
        fn is_remote_captured(&self) -> bool {
            self.0.captured.load(Ordering::Acquire)
        }
        fn stop(&self) {}
    }

    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let mut rx = configure(&engine);
    let mut events = engine.subscribe();

    // Host has 2 monitors: Left (0..1920, primary) + Right (1920..3840, secondary).
    // Headless peer has ONLY 1 monitor (1920x1080) -> cannot do dual extended, must share edge monitor!
    let host_dual = ScreenInfo {
        virtual_x: 0,
        virtual_y: 0,
        virtual_width: 3840,
        virtual_height: 1080,
        monitors: vec![
            MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: false,
            },
        ],
    };
    let peer_single = ScreenInfo::default();
    {
        let mut g = engine.inner.write();
        g.config.edge_switch_delay_ms = 0;
        g.config.fullscreen_guard_enabled = false;
        g.local_screen = host_dual.clone();
        g.topology = TopologyMap::new(host_dual.clone());
        g.topology.upsert_client("win".into(), peer_single.clone(), Some(GridPos { x: 1, y: 0 }));
        let p = g.peers.get_mut("win").unwrap();
        p.desktop_v5_capable = true;
        p.screen = peer_single.clone();
    }

    let mock = SharedMock::new();
    let cap: Arc<Box<dyn InputCaptureHandle>> = Arc::new(Box::new(SharedCap(mock.clone())));
    let mut hot_remote = None;
    let mut before = Instant::now() - Duration::from_secs(5);
    let rt = tokio::runtime::Handle::current();

    // Case 1: Headless on RIGHT -> must share Host RIGHT monitor (1920..3840), NOT primary Left!
    engine.process_host_captured_event(
        CapturedEvent::LocalMouseMove { x: 3839, y: 540 },
        &cap,
        &mut None,
        &mut 0,
        &mut (3839, 540),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert!(matches!(rx.try_recv(), Ok(ControlMessage::DesktopStream(Some(_)))));
    let mut opened_right = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let EngineEvent::UiAction(UiActionEvent::OpenDesktop { monitors, .. }) = ev {
            opened_right = monitors;
        }
    }
    assert_eq!(opened_right.len(), 1);
    assert_eq!(opened_right[0].x, 1920, "headless on Right must open on Host Right monitor");

    let id_r = engine.inner.read().viewer.as_ref().unwrap().id.clone();
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        v.displays[0].frame = Some(Arc::new(frame()));
        v.displays[0].seq = 1;
    }
    assert!(engine.confirm_frame(&id_r, 1));
    assert!(engine.window_ready(&id_r));
    engine.process_host_captured_event(
        CapturedEvent::LocalMouseMove { x: 3839, y: 540 },
        &cap,
        &mut None,
        &mut 0,
        &mut (3839, 540),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert_eq!(*mock.clip.lock(), Some((1920, 0, 3840, 1080)));

    // Exiting leftward across bezel from Host Right monitor glides onto Host Left monitor (x ~ 1909)!
    engine.last_switch_ms.store(0, Ordering::Release);
    before = Instant::now() - Duration::from_secs(5);
    engine.process_host_captured_event(
        CapturedEvent::HeadlessNativeMove {
            x: 1920,
            y: 540,
            push_x: -24,
            push_y: 0,
        },
        &cap,
        &mut None,
        &mut 0,
        &mut (1920, 540),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert!(matches!(engine.inner.read().active_target, ActiveTarget::Local));
    let (rx_pos, ry_pos) = mock.return_pos.lock().expect("return pos recorded");
    assert!((1900..1920).contains(&rx_pos), "expected bezel glide into Left monitor, got x={rx_pos}");
    assert!((530..=550).contains(&ry_pos));
    while rx.try_recv().is_ok() {}
    while events.try_recv().is_ok() {}

    // Case 2: Swap Host primary to Right (0..1920), Left is secondary (-1920..0); place Headless on LEFT.
    let host_left_sec = ScreenInfo {
        virtual_x: -1920,
        virtual_y: 0,
        virtual_width: 3840,
        virtual_height: 1080,
        monitors: vec![
            MonitorRect {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: false,
            },
            MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
        ],
    };
    {
        let mut g = engine.inner.write();
        g.local_screen = host_left_sec.clone();
        g.topology.update_host_screen(host_left_sec);
        g.topology.set_client_position("win", GridPos { x: -1, y: 0 });
    }
    engine.last_switch_ms.store(0, Ordering::Release);
    before = Instant::now() - Duration::from_secs(5);
    engine.process_host_captured_event(
        CapturedEvent::LocalMouseMove { x: -1920, y: 540 },
        &cap,
        &mut None,
        &mut 0,
        &mut (-1920, 540),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    let mut opened_left = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let EngineEvent::UiAction(UiActionEvent::OpenDesktop { monitors, .. }) = ev {
            opened_left = monitors;
        }
    }
    assert_eq!(opened_left.len(), 1);
    assert_eq!(opened_left[0].x, -1920, "headless on Left must open on Host Left monitor even when secondary");

    let id_l = engine.inner.read().viewer.as_ref().unwrap().id.clone();
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        v.displays[0].frame = Some(Arc::new(frame()));
        v.displays[0].seq = 1;
    }
    assert!(engine.confirm_frame(&id_l, 1));
    assert!(engine.window_ready(&id_l));
    engine.process_host_captured_event(
        CapturedEvent::LocalMouseMove { x: -1920, y: 540 },
        &cap,
        &mut None,
        &mut 0,
        &mut (-1920, 540),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    assert_eq!(*mock.clip.lock(), Some((-1920, 0, 0, 1080)));

    // Exiting rightward across bezel from Host Left (-1920..0) glides onto Host Right (x ~ 10)!
    engine.last_switch_ms.store(0, Ordering::Release);
    before = Instant::now() - Duration::from_secs(5);
    engine.process_host_captured_event(
        CapturedEvent::HeadlessNativeMove {
            x: -1,
            y: 540,
            push_x: 24,
            push_y: 0,
        },
        &cap,
        &mut None,
        &mut 0,
        &mut (-1, 540),
        &mut (Instant::now(), false),
        &mut before,
        &mut hot_remote,
        &rt,
    );
    let (rx_pos2, _) = mock.return_pos.lock().expect("return pos recorded");
    assert!((1..=20).contains(&rx_pos2), "expected bezel glide into Right monitor, got x={rx_pos2}");
}

#[tokio::test]
async fn multi_monitor_headless_falls_back_to_edge_matched_single_screen_when_secondary_fails() {
    let dir = TempDir::new().unwrap();
    let engine = isolated_engine(&dir);
    let mut rx = configure(&engine);
    let mut events = engine.subscribe();

    let dual = ScreenInfo {
        virtual_x: 0,
        virtual_y: 0,
        virtual_width: 3840,
        virtual_height: 1080,
        monitors: vec![
            MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            },
            MonitorRect {
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: false,
            },
        ],
    };
    {
        let mut g = engine.inner.write();
        g.config.edge_switch_delay_ms = 0;
        g.config.fullscreen_guard_enabled = false;
        g.local_screen = dual.clone();
        g.topology = TopologyMap::new(dual.clone());
        g.topology.upsert_client("win".into(), dual.clone(), Some(GridPos { x: 1, y: 0 }));
        let p = g.peers.get_mut("win").unwrap();
        p.desktop_v5_capable = true;
        p.screen = dual.clone();
    }

    // Step 1: Crossing Right edge tries extended dual-screen FIRST!
    route(&engine, CapturedEvent::LocalMouseMove { x: 3839, y: 540 });
    let key1 = match rx.try_recv().expect("DesktopStreamMulti sent") {
        ControlMessage::DesktopStreamMulti { key, count } => {
            assert_eq!(count, 2);
            key
        }
        other => panic!("expected DesktopStreamMulti, got {other:?}"),
    };
    while events.try_recv().is_ok() {}

    // Step 2: Secondary display (display_index = 1) fails -> seamlessly falls back to Host Right single screen!
    engine.end_display_stream(key1, 1, "recv_eof");
    assert_eq!(rx.try_recv().unwrap(), ControlMessage::DesktopStream(None));
    assert!(matches!(rx.try_recv(), Ok(ControlMessage::DesktopStream(Some(_)))));

    let mut fallback_monitors = Vec::new();
    let mut saw_error_toast = false;
    while let Ok(ev) = events.try_recv() {
        match ev {
            EngineEvent::UiAction(UiActionEvent::OpenDesktop { monitors, .. }) => {
                fallback_monitors = monitors;
            }
            EngineEvent::OverlayEffect(OverlayEffectEvent::HandoffToast { kind, .. })
                if kind == "连接中断" =>
            {
                saw_error_toast = true;
            }
            _ => {}
        }
    }
    assert!(!saw_error_toast, "fallback must not flash disconnect error toast");
    assert_eq!(fallback_monitors.len(), 1);
    assert_eq!(fallback_monitors[0].x, 1920, "fallback for Right peer must open on Host Right monitor");

    let id2 = engine.inner.read().viewer.as_ref().unwrap().id.clone();
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        assert_eq!(v.displays.len(), 1);
        v.displays[0].frame = Some(Arc::new(frame()));
        v.displays[0].seq = 1;
    }
    assert!(engine.confirm_frame(&id2, 1));
    assert!(engine.window_ready(&id2));

    // Step 3: Closing and re-entering during cooldown skips broken multi-screen immediately.
    engine.inner.write().close_view();
    while rx.try_recv().is_ok() {}
    route(&engine, CapturedEvent::LocalMouseMove { x: 3839, y: 540 });
    assert!(matches!(rx.try_recv(), Ok(ControlMessage::DesktopStream(Some(_)))));

    // Step 4: Peer sends ScreenUpdate -> cooldown cleared, tries extended dual-screen again!
    engine.handle_host_incoming_control_async("win", "work", ControlMessage::ScreenUpdate(dual)).await;
    while rx.try_recv().is_ok() {}
    // Move away from the right edge to clear `recover_view`'s anti-bounce `blocked_edge`.
    route(&engine, CapturedEvent::LocalMouseMove { x: 2500, y: 540 });
    engine.last_switch_ms.store(0, Ordering::Release);
    route(&engine, CapturedEvent::LocalMouseMove { x: 3839, y: 540 });
    assert!(matches!(
        rx.try_recv(),
        Ok(ControlMessage::DesktopStreamMulti { count: 2, .. })
    ));

    // Step 5: Secondary display painting timeout (display 0 painted, display 1 stuck >= 2.5s) ->
    // expire_view() falls back to single screen AND returns false so edge_dwell stays armed!
    let id3 = engine.inner.read().viewer.as_ref().unwrap().id.clone();
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        v.displays[0].frame = Some(Arc::new(frame()));
        v.displays[0].seq = 1;
    }
    assert!(engine.confirm_frame_for(&id3, 0, 1));
    {
        let mut g = engine.inner.write();
        let v = g.viewer.as_mut().unwrap();
        v.started = Instant::now() - Duration::from_secs(3);
    }
    assert!(!engine.expire_view(), "partial timeout should trigger fallback instead of expiring");
    let g = engine.inner.read();
    let v = g.viewer.as_ref().expect("fallback single viewer active");
    assert_eq!(v.displays.len(), 1);
    assert_eq!(v.displays[0].host_monitor.x, 1920);
}
