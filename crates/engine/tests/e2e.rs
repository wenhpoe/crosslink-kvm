use crosslink_engine::config::GridPos;
use crosslink_engine::topology::{detect_edge_hit, reentry_coords, TopologyMap, HOST_NODE_ID};
use crosslink_net::crypto::compute_fingerprint;
use crosslink_net::transfer::{
    collect_transfer_entries, receive_bulk_item, send_clipboard_image_bulk, send_files,
    BulkReceivedItem,
};
use crosslink_net::{accept_handshake, connect_handshake};
use crosslink_protocol::{
    ChannelKind, ControlMessage, DeviceIdentity, Edge, FileDropBehavior, InputEvent, KeyCode,
    OsKind, ScreenInfo,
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
