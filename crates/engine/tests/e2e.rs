use crosslink_engine::config::GridPos;
use crosslink_engine::topology::{detect_edge_hit, reentry_coords, TopologyMap, HOST_NODE_ID};
use crosslink_engine::vault::ClipboardVault;
use crosslink_net::crypto::compute_fingerprint;
use crosslink_net::transfer::{
    build_file_offers, collect_transfer_entries, receive_bulk_item, send_clipboard_image_bulk,
    send_files, send_pin_image_bulk, send_screen_frame_bulk, BulkReceivedItem,
};
use crosslink_net::{accept_handshake, connect_handshake};
use crosslink_protocol::{
    ChannelKind, ControlMessage, DeviceIdentity, DropTargetKind, Edge, FileDropBehavior,
    HandoffKind, InputEvent, KeyCode, OsKind, ScreenInfo, StreamQuality,
};
use tokio::net::TcpListener;

#[tokio::test]
async fn e2e_encrypted_control_and_sha256_bulk_file_transfer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let pin = "519824";

    let host_id = DeviceIdentity {
        device_id: "host-e2e".into(),
        device_name: "WinDesktop".into(),
        os: OsKind::Windows,
        fingerprint: compute_fingerprint("host-e2e"),
    };
    let client_id = DeviceIdentity {
        device_id: "client-e2e".into(),
        device_name: "MacBookPro".into(),
        os: OsKind::MacOS,
        fingerprint: compute_fingerprint("client-e2e"),
    };

    // Prepare temp source file & destination folder
    let tmp_root = std::env::temp_dir().join(format!("crosslink-e2e-{}", uuid::Uuid::new_v4()));
    let src_dir = tmp_root.join("src");
    let dst_dir = tmp_root.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let src_file = src_dir.join("notes.txt");
    let content = b"CrossLink KVM end-to-end encrypted LAN transfer payload!\n".repeat(4096);
    std::fs::write(&src_file, &content).unwrap();

    // Server task accepts 1 ControlInput + 1 BulkTransfer connection
    let host_id_clone = host_id.clone();
    let dst_dir_clone = dst_dir.clone();
    let server_task = tokio::spawn(async move {
        // 1. Control channel
        let (sock1, peer1) = listener.accept().await.unwrap();
        let mut ctrl = accept_handshake(
            sock1,
            peer1,
            host_id_clone.clone(),
            ScreenInfo::default(),
            pin,
        )
        .await
        .unwrap();
        assert_eq!(ctrl.channel, ChannelKind::ControlInput);

        // Send Enter + synthetic keystroke (Ctrl+C -> Cmd+C swap tested)
        ctrl.writer
            .send(&ControlMessage::Enter {
                edge: Edge::Left,
                normalized_pos: 0.5,
            })
            .await
            .unwrap();
        ctrl.writer
            .send(&ControlMessage::Input(InputEvent::Key {
                code: KeyCode::ControlLeft.swap_ctrl_meta(),
                pressed: true,
            }))
            .await
            .unwrap();

        let pong: ControlMessage = ctrl.reader.recv().await.unwrap();
        assert_eq!(pong, ControlMessage::Pong { timestamp_ms: 12345 });

        // 2. Bulk channel receives file with SHA-256 verification
        let (sock2, peer2) = listener.accept().await.unwrap();
        let mut bulk = accept_handshake(sock2, peer2, host_id_clone, ScreenInfo::default(), pin)
            .await
            .unwrap();
        assert_eq!(bulk.channel, ChannelKind::BulkTransfer);

        let item = receive_bulk_item(&mut bulk.reader, "MacBookPro".into(), &dst_dir_clone, |_| {})
            .await
            .unwrap();
        let (saved, drop_behavior) = match item {
            BulkReceivedItem::Files {
                saved_paths,
                drop_behavior,
                ..
            } => (saved_paths, drop_behavior),
            other => panic!("unexpected bulk item: {other:?}"),
        };
        assert_eq!(drop_behavior, FileDropBehavior::SetClipboard);
        assert_eq!(saved.len(), 1);
        let received_bytes = std::fs::read(&saved[0]).unwrap();
        assert_eq!(received_bytes, content);
    });

    // Client connects ControlInput
    let mut cli_ctrl = connect_handshake(
        &addr.to_string(),
        ChannelKind::ControlInput,
        client_id.clone(),
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();

    let enter: ControlMessage = cli_ctrl.reader.recv().await.unwrap();
    assert_eq!(
        enter,
        ControlMessage::Enter {
            edge: Edge::Left,
            normalized_pos: 0.5
        }
    );
    let key_msg: ControlMessage = cli_ctrl.reader.recv().await.unwrap();
    assert_eq!(
        key_msg,
        ControlMessage::Input(InputEvent::Key {
            code: KeyCode::MetaLeft,
            pressed: true,
        })
    );
    cli_ctrl
        .writer
        .send(&ControlMessage::Pong { timestamp_ms: 12345 })
        .await
        .unwrap();

    // Client connects BulkTransfer and sends file
    let mut cli_bulk = connect_handshake(
        &addr.to_string(),
        ChannelKind::BulkTransfer,
        client_id,
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();

    let entries = collect_transfer_entries(&[src_file]).unwrap();
    let mut saw_complete = false;
    send_files(
        &mut cli_bulk.writer,
        "tx-1".into(),
        "WinDesktop".into(),
        &entries,
        FileDropBehavior::SetClipboard,
        |p| {
            if matches!(p.status, crosslink_net::transfer::TransferStatus::Completed) {
                saw_complete = true;
            }
        },
    )
    .await
    .unwrap();
    assert!(saw_complete);

    server_task.await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[test]
fn multi_machine_chain_topology_and_reentry() {
    let screen = ScreenInfo::default();
    let mut topo = TopologyMap::new(screen.clone());

    topo.upsert_client("mac".into(), screen.clone(), Some(GridPos { x: 1, y: 0 }));
    topo.upsert_client("linux".into(), screen.clone(), Some(GridPos { x: 2, y: 0 }));

    // Host right -> mac -> right -> linux -> left -> mac -> left -> Host
    let n1 = topo.neighbor_of(HOST_NODE_ID, Edge::Right).unwrap();
    assert_eq!(n1.device_id, "mac");
    let n2 = topo.neighbor_of("mac", Edge::Right).unwrap();
    assert_eq!(n2.device_id, "linux");
    let back1 = topo.neighbor_of("linux", Edge::Left).unwrap();
    assert_eq!(back1.device_id, "mac");
    let back2 = topo.neighbor_of("mac", Edge::Left).unwrap();
    assert_eq!(back2.device_id, HOST_NODE_ID);

    // Reentry inset does not immediately re-trigger edge hit
    let (rx, ry) = reentry_coords(&screen, Edge::Right, 0.5);
    assert_eq!(detect_edge_hit(&screen, rx, ry, 28), None);
}

#[tokio::test]
async fn e2e_cross_screen_drag_and_bulk_clipboard_image_offload() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let pin = "842190";

    let host_id = DeviceIdentity {
        device_id: "host-drag".into(),
        device_name: "WinHost".into(),
        os: OsKind::Windows,
        fingerprint: compute_fingerprint("host-drag"),
    };
    let client_id = DeviceIdentity {
        device_id: "client-drag".into(),
        device_name: "MacClient".into(),
        os: OsKind::MacOS,
        fingerprint: compute_fingerprint("client-drag"),
    };

    let tmp_root = std::env::temp_dir().join(format!("crosslink-drag-{}", uuid::Uuid::new_v4()));
    let src_dir = tmp_root.join("src");
    let dst_dir = tmp_root.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let src_file = src_dir.join("design.png");
    let file_payload = vec![0xABu8; 96 * 1024];
    std::fs::write(&src_file, &file_payload).unwrap();

    let img_payload = vec![0xCDu8; 80 * 1024];
    let img_hash = [7u8; 32];

    let host_clone = host_id.clone();
    let dst_clone = dst_dir.clone();
    let expected_file = file_payload.clone();
    let expected_img = img_payload.clone();

    let srv = tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        let mut bulk = accept_handshake(sock, peer, host_clone, ScreenInfo::default(), pin)
            .await
            .unwrap();

        // 1. Receive offloaded large clipboard PNG image
        match receive_bulk_item(&mut bulk.reader, "MacClient".into(), &dst_clone, |_| {})
            .await
            .unwrap()
        {
            BulkReceivedItem::ClipboardImage {
                width,
                height,
                png_bytes,
                content_hash,
                ..
            } => {
                assert_eq!((width, height), (2560, 1440));
                assert_eq!(content_hash, img_hash);
                assert_eq!(png_bytes, expected_img);
            }
            other => panic!("expected ClipboardImage, got {other:?}"),
        }

        // 2. Receive cross-screen dragged file batch
        match receive_bulk_item(&mut bulk.reader, "MacClient".into(), &dst_clone, |_| {})
            .await
            .unwrap()
        {
            BulkReceivedItem::Files {
                transfer_id,
                saved_paths,
                drop_behavior,
            } => {
                assert_eq!(transfer_id, "drag-tx-1");
                assert_eq!(drop_behavior, FileDropBehavior::CrossScreenDrop);
                assert_eq!(saved_paths.len(), 1);
                assert_eq!(std::fs::read(&saved_paths[0]).unwrap(), expected_file);
            }
            other => panic!("expected Files, got {other:?}"),
        }
    });

    let mut cli_bulk = connect_handshake(
        &addr.to_string(),
        ChannelKind::BulkTransfer,
        client_id,
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();

    send_clipboard_image_bulk(
        &mut cli_bulk.writer,
        "client-drag".into(),
        img_hash,
        2560,
        1440,
        img_payload,
    )
    .await
    .unwrap();

    let entries = collect_transfer_entries(&[src_file]).unwrap();
    send_files(
        &mut cli_bulk.writer,
        "drag-tx-1".into(),
        "WinHost".into(),
        &entries,
        FileDropBehavior::CrossScreenDrop,
        |_| {},
    )
    .await
    .unwrap();

    srv.await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[tokio::test]
async fn e2e_v020_handoff_sidecar_screen_frame_and_vault() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let pin = "202699";

    let host_id = DeviceIdentity {
        device_id: "host-v020".into(),
        device_name: "WinStudio".into(),
        os: OsKind::Windows,
        fingerprint: compute_fingerprint("host-v020"),
    };
    let client_id = DeviceIdentity {
        device_id: "client-v020".into(),
        device_name: "MacStudio".into(),
        os: OsKind::MacOS,
        fingerprint: compute_fingerprint("client-v020"),
    };

    let tmp_dir = std::env::temp_dir().join(format!("crosslink-v020-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let dst_dir = tmp_dir.clone();
    let host_clone = host_id.clone();

    let srv = tokio::spawn(async move {
        let (s1, p1) = listener.accept().await.unwrap();
        let mut ctrl = accept_handshake(s1, p1, host_clone.clone(), ScreenInfo::default(), pin)
            .await
            .unwrap();

        ctrl.writer
            .send(&ControlMessage::PeerInfo {
                mac_address: Some("AA:BB:CC:DD:EE:FF".into()),
                audio_supported: true,
                virtual_display_supported: true,
            })
            .await
            .unwrap();
        ctrl.writer
            .send(&ControlMessage::HandoffOpen {
                from_device: "WinStudio".into(),
                kind: HandoffKind::Url,
                content: "https://github.com/wenhpoe/crosslink-kvm".into(),
            })
            .await
            .unwrap();
        ctrl.writer
            .send(&ControlMessage::SidecarControl {
                enabled: true,
                width: 1920,
                height: 1080,
                fps: 30,
            })
            .await
            .unwrap();

        let reply: ControlMessage = ctrl.reader.recv().await.unwrap();
        assert_eq!(
            reply,
            ControlMessage::SidecarInput {
                monitor_index: 1,
                event: InputEvent::MouseMoveAbs {
                    norm_x: 0.5,
                    norm_y: 0.25
                },
            }
        );

        let (s2, p2) = listener.accept().await.unwrap();
        let mut bulk = accept_handshake(s2, p2, host_clone, ScreenInfo::default(), pin)
            .await
            .unwrap();
        match receive_bulk_item(&mut bulk.reader, "MacStudio".into(), &dst_dir, |_| {})
            .await
            .unwrap()
        {
            BulkReceivedItem::ScreenFrame {
                device_id,
                monitor_index,
                width,
                height,
                quality,
                jpeg_bytes,
            } => {
                assert_eq!(device_id, "client-v020");
                assert_eq!(monitor_index, 1);
                assert_eq!((width, height), (960, 540));
                assert_eq!(quality, StreamQuality::SidecarHd);
                assert_eq!(jpeg_bytes, vec![0xFF, 0xD8, 0xFF, 0xD9]);
            }
            other => panic!("expected ScreenFrame, got {other:?}"),
        }
    });

    let mut cli_ctrl = connect_handshake(
        &addr.to_string(),
        ChannelKind::ControlInput,
        client_id.clone(),
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();

    let m1: ControlMessage = cli_ctrl.reader.recv().await.unwrap();
    assert!(matches!(
        m1,
        ControlMessage::PeerInfo {
            audio_supported: true,
            virtual_display_supported: true,
            ..
        }
    ));
    let m2: ControlMessage = cli_ctrl.reader.recv().await.unwrap();
    assert!(matches!(
        m2,
        ControlMessage::HandoffOpen {
            kind: HandoffKind::Url,
            ..
        }
    ));
    let m3: ControlMessage = cli_ctrl.reader.recv().await.unwrap();
    assert!(matches!(
        m3,
        ControlMessage::SidecarControl {
            enabled: true,
            width: 1920,
            height: 1080,
            fps: 30
        }
    ));
    cli_ctrl
        .writer
        .send(&ControlMessage::SidecarInput {
            monitor_index: 1,
            event: InputEvent::MouseMoveAbs {
                norm_x: 0.5,
                norm_y: 0.25,
            },
        })
        .await
        .unwrap();

    let mut cli_bulk = connect_handshake(
        &addr.to_string(),
        ChannelKind::BulkTransfer,
        client_id,
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();
    send_screen_frame_bulk(
        &mut cli_bulk.writer,
        "client-v020".into(),
        1,
        960,
        540,
        StreamQuality::SidecarHd,
        vec![0xFF, 0xD8, 0xFF, 0xD9],
    )
    .await
    .unwrap();

    srv.await.unwrap();

    // Verify Unified Clipboard Vault dedupe, pin, clear-unpinned & disk persistence
    let vault_path = tmp_dir.join("vault.json");
    let mut vault = ClipboardVault::load_from_path(vault_path.clone());
    vault.record_text("12:00:00".into(), "WinStudio".into(), "hello crosslink".into(), [1u8; 32]);
    vault.record_text("12:00:01".into(), "MacStudio".into(), "pinned secret".into(), [2u8; 32]);
    vault.record_text("12:00:02".into(), "WinStudio".into(), "hello crosslink".into(), [1u8; 32]); // dedupe!
    assert_eq!(vault.items().len(), 2);
    let pin_id = vault
        .items()
        .iter()
        .find(|i| i.summary.contains("pinned"))
        .unwrap()
        .id
        .clone();
    vault.toggle_pin(&pin_id);
    vault.clear_unpinned();
    assert_eq!(vault.items().len(), 1);
    assert!(vault.items()[0].pinned);

    let reloaded = ClipboardVault::load_from_path(vault_path);
    assert_eq!(reloaded.items().len(), 1);
    assert_eq!(reloaded.items()[0].full_text.as_deref(), Some("pinned secret"));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v030_snip_start_and_cross_device_pin_handoff() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let pin = "303099";

    let host_id = DeviceIdentity {
        device_id: "host-v030".into(),
        device_name: "WinDesk".into(),
        os: OsKind::Windows,
        fingerprint: compute_fingerprint("host-v030"),
    };
    let client_id = DeviceIdentity {
        device_id: "client-v030".into(),
        device_name: "MacAir".into(),
        os: OsKind::MacOS,
        fingerprint: compute_fingerprint("client-v030"),
    };

    let tmp_dir = std::env::temp_dir().join(format!("crosslink-v030-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let dst_dir = tmp_dir.clone();
    let host_clone = host_id.clone();

    let fake_png = vec![137u8, 80, 78, 71, 13, 10, 26, 10, 1, 2, 3, 4];
    let expected_png = fake_png.clone();

    let srv = tokio::spawn(async move {
        let (s1, p1) = listener.accept().await.unwrap();
        let mut ctrl = accept_handshake(s1, p1, host_clone.clone(), ScreenInfo::default(), pin)
            .await
            .unwrap();
        ctrl.writer.send(&ControlMessage::SnipStart).await.unwrap();
        ctrl.writer
            .send(&ControlMessage::PinCarryDrop {
                pin_id: "pin-abc".into(),
            })
            .await
            .unwrap();

        let (s2, p2) = listener.accept().await.unwrap();
        let mut bulk = accept_handshake(s2, p2, host_clone, ScreenInfo::default(), pin)
            .await
            .unwrap();
        match receive_bulk_item(&mut bulk.reader, "MacAir".into(), &dst_dir, |_| {})
            .await
            .unwrap()
        {
            BulkReceivedItem::PinImage {
                pin_id,
                target_device_id,
                origin_device_name,
                logical_width,
                logical_height,
                scale,
                opacity,
                entry_edge,
                normalized_pos,
                carry_mode,
                png_bytes,
            } => {
                assert_eq!(pin_id, "pin-abc");
                assert_eq!(target_device_id.as_deref(), Some("host-v030"));
                assert_eq!(origin_device_name, "MacAir");
                assert_eq!((logical_width, logical_height), (360, 240));
                assert!((scale - 1.2).abs() < 1e-4);
                assert!((opacity - 0.85).abs() < 1e-4);
                assert_eq!(entry_edge, Some(Edge::Right));
                assert!((normalized_pos - 0.35).abs() < 1e-4);
                assert!(carry_mode);
                assert_eq!(png_bytes, expected_png);
            }
            other => panic!("expected PinImage, got {other:?}"),
        }
    });

    let mut cli_ctrl = connect_handshake(
        &addr.to_string(),
        ChannelKind::ControlInput,
        client_id.clone(),
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();
    assert_eq!(
        cli_ctrl.reader.recv::<ControlMessage>().await.unwrap(),
        ControlMessage::SnipStart
    );
    assert_eq!(
        cli_ctrl.reader.recv::<ControlMessage>().await.unwrap(),
        ControlMessage::PinCarryDrop {
            pin_id: "pin-abc".into()
        }
    );

    let mut cli_bulk = connect_handshake(
        &addr.to_string(),
        ChannelKind::BulkTransfer,
        client_id,
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();
    send_pin_image_bulk(
        &mut cli_bulk.writer,
        "pin-abc".into(),
        Some("host-v030".into()),
        "MacAir".into(),
        360,
        240,
        1.2,
        0.85,
        Some(Edge::Right),
        0.35,
        true,
        fake_png,
    )
    .await
    .unwrap();

    srv.await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn e2e_v033_client_to_host_file_drag_and_edge_probe() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let pin = "330088";

    let host_id = DeviceIdentity {
        device_id: "host-v033".into(),
        device_name: "MacHost".into(),
        os: OsKind::MacOS,
        fingerprint: compute_fingerprint("host-v033"),
    };
    let client_id = DeviceIdentity {
        device_id: "client-v033".into(),
        device_name: "WinClient".into(),
        os: OsKind::Windows,
        fingerprint: compute_fingerprint("client-v033"),
    };

    let tmp_dir = std::env::temp_dir().join(format!("crosslink-v033-{}", uuid::Uuid::new_v4()));
    let src_dir = tmp_dir.join("client_src");
    let host_dst_dir = tmp_dir.join("host_dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&host_dst_dir).unwrap();

    let src_file = src_dir.join("from-client.txt");
    let payload = b"Client -> Host bidirectional cross-screen file drag works!".to_vec();
    std::fs::write(&src_file, &payload).unwrap();

    let host_clone = host_id.clone();
    let host_dst = host_dst_dir.clone();
    let expected = payload.clone();

    let srv = tokio::spawn(async move {
        let (s1, p1) = listener.accept().await.unwrap();
        let mut ctrl = accept_handshake(s1, p1, host_clone.clone(), ScreenInfo::default(), pin)
            .await
            .unwrap();

        // 1. Host probes Client edge while Left Mouse Button is held
        ctrl.writer
            .send(&ControlMessage::EdgeDragProbe {
                edge: Edge::Left,
                normalized_pos: 0.52,
            })
            .await
            .unwrap();

        // 2. Host receives Client -> Host FileDragStart + FileDragDrop
        match ctrl.reader.recv::<ControlMessage>().await.unwrap() {
            ControlMessage::FileDragStart {
                transfer_id,
                files,
                edge,
                ..
            } => {
                assert_eq!(transfer_id, "drag-c2h-01");
                assert_eq!(files.len(), 1);
                assert_eq!(edge, Edge::Right);
            }
            other => panic!("expected FileDragStart from Client, got {other:?}"),
        }

        // 3. Host receives Client -> Host CrossScreenDrop Bulk file
        let (s2, p2) = listener.accept().await.unwrap();
        let mut bulk = accept_handshake(s2, p2, host_clone, ScreenInfo::default(), pin)
            .await
            .unwrap();
        match receive_bulk_item(&mut bulk.reader, "WinClient".into(), &host_dst, |_| {})
            .await
            .unwrap()
        {
            BulkReceivedItem::Files {
                transfer_id,
                saved_paths,
                drop_behavior,
            } => {
                assert_eq!(transfer_id, "drag-c2h-01");
                assert_eq!(drop_behavior, FileDropBehavior::CrossScreenDrop);
                assert_eq!(saved_paths.len(), 1);
                assert_eq!(std::fs::read(&saved_paths[0]).unwrap(), expected);
            }
            other => panic!("expected CrossScreenDrop files on Host, got {other:?}"),
        }

        // 4. Host receives FileDragDrop and replies with FileDragResult
        assert_eq!(
            ctrl.reader.recv::<ControlMessage>().await.unwrap(),
            ControlMessage::FileDragDrop {
                transfer_id: "drag-c2h-01".into()
            }
        );
        ctrl.writer
            .send(&ControlMessage::FileDragResult {
                transfer_id: "drag-c2h-01".into(),
                success: true,
                file_count: 1,
                summary: "from-client.txt".into(),
                target_kind: DropTargetKind::Desktop,
                destination_label: "桌面".into(),
                destination_path: Some(host_dst.to_string_lossy().to_string()),
                note: None,
            })
            .await
            .unwrap();
    });

    let mut cli_ctrl = connect_handshake(
        &addr.to_string(),
        ChannelKind::ControlInput,
        client_id.clone(),
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();

    // Client receives EdgeDragProbe from Host
    assert_eq!(
        cli_ctrl.reader.recv::<ControlMessage>().await.unwrap(),
        ControlMessage::EdgeDragProbe {
            edge: Edge::Left,
            normalized_pos: 0.52,
        }
    );

    // Client initiates FileDragStart + Bulk CrossScreenDrop + FileDragDrop
    let entries = collect_transfer_entries(&[src_file]).unwrap();
    let (offers, total_bytes) = build_file_offers(&entries);
    cli_ctrl
        .writer
        .send(&ControlMessage::FileDragStart {
            transfer_id: "drag-c2h-01".into(),
            files: offers,
            total_bytes,
            edge: Edge::Right,
            normalized_pos: 0.52,
        })
        .await
        .unwrap();

    let mut cli_bulk = connect_handshake(
        &addr.to_string(),
        ChannelKind::BulkTransfer,
        client_id,
        ScreenInfo::default(),
        pin,
    )
    .await
    .unwrap();
    send_files(
        &mut cli_bulk.writer,
        "drag-c2h-01".into(),
        "MacHost".into(),
        &entries,
        FileDropBehavior::CrossScreenDrop,
        |_| {},
    )
    .await
    .unwrap();

    cli_ctrl
        .writer
        .send(&ControlMessage::FileDragDrop {
            transfer_id: "drag-c2h-01".into(),
        })
        .await
        .unwrap();

    match cli_ctrl.reader.recv::<ControlMessage>().await.unwrap() {
        ControlMessage::FileDragResult {
            transfer_id,
            success,
            target_kind,
            ..
        } => {
            assert_eq!(transfer_id, "drag-c2h-01");
            assert!(success);
            assert_eq!(target_kind, DropTargetKind::Desktop);
        }
        other => panic!("expected FileDragResult on Client, got {other:?}"),
    }

    srv.await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
