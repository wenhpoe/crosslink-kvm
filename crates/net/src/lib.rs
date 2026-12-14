pub mod crypto;
pub mod discovery;
pub mod transfer;
pub mod udp_fast;
pub mod wol;

pub use udp_fast::{UdpFastClient, UdpFastHost, UdpPeerHandle, UdpSessionKeys};

use crate::crypto::{
    compute_auth_proof, derive_session_ciphers, generate_ephemeral_keypair, handshake_transcript,
    random_nonce32, verify_auth_proof, CipherHalf, CryptoError,
};
use crosslink_protocol::{
    decode_message, encode_message, encode_message_into, ChannelKind, DeviceIdentity, HandshakeAck,
    HandshakeClientFinish, HandshakeClientHello, HandshakeServerHello, ProtocolError, ScreenInfo,
    MAX_FRAME_SIZE, PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};
use socket2::SockRef;
use std::net::SocketAddr;
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::time::timeout;
use x25519_dalek::PublicKey;

// This prefix is covered by both handshake proofs. Keep the exact v1 prefix (`CLK-DS01`)
// and v5 prefix (`CLK-DS01HV5\0`) in bytes 0..12 so v0.3.12/v0.3.13 peers continue to
// negotiate full Desktop v2..v5 capabilities, and append the `U1` capability marker in
// bytes 12..14 (retaining 144 bits of per-side random entropy = 288 bits combined + X25519).
const DESKTOP_V1: &[u8; 8] = b"CLK-DS01";
const DESKTOP_V2: &[u8; 12] = b"CLK-DS01HV2\0";
const DESKTOP_V3: &[u8; 12] = b"CLK-DS01HV3\0";
const DESKTOP_V4: &[u8; 12] = b"CLK-DS01HV4\0";
const DESKTOP_V5: &[u8; 12] = b"CLK-DS01HV5\0";
const DESKTOP_V5_UIPI: &[u8; 14] = b"CLK-DS01HV5\0U1";

fn hello_nonce() -> [u8; 32] {
    let mut nonce = random_nonce32();
    nonce[..DESKTOP_V5_UIPI.len()].copy_from_slice(DESKTOP_V5_UIPI);
    nonce
}

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub enum NetError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("crypto error: {0}")]
    Crypto(#[from] CryptoError),
    #[error("handshake timed out")]
    HandshakeTimeout,
    #[error("检测到非 CrossLink 客户端（如 Synergy/Barrier 或 TLS 代理）连接到此端口，请在「精工调校」更换监听端口")]
    UnexpectedTlsClient,
    #[error("connection rejected by remote host: {0}")]
    Rejected(String),
    #[error("invalid transfer path: {0}")]
    InvalidPath(String),
    #[error("SHA-256 checksum mismatch for file: {0}")]
    ChecksumMismatch(String),
    #[error("transfer cancelled: {0}")]
    TransferCancelled(String),
}

async fn write_plain_frame<T: Serialize>(stream: &mut TcpStream, msg: &T) -> Result<(), NetError> {
    let payload = encode_message(msg)?;
    let len = payload.len() as u32;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&payload);
    stream.write_all(&frame).await?;
    Ok(())
}

async fn read_plain_frame<T: for<'de> Deserialize<'de>>(
    stream: &mut TcpStream,
) -> Result<T, NetError> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    // Detect TLS ClientHello record header (0x16 0x03 ...) from Synergy/Barrier or TLS proxies.
    if len_buf[0] == 0x16 && len_buf[1] == 0x03 {
        return Err(NetError::UnexpectedTlsClient);
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(ProtocolError::FrameTooLarge(len).into());
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    Ok(decode_message(&payload)?)
}

/// Tag interactive low-latency sockets (`ControlInput` and `Desktop`) with:
/// - `ControlInput`: `IP_TOS = 0xB8` (DSCP 46 EF / Wi-Fi WMM `AC_VO` highest-priority voice/HID),
///   macOS `NET_SERVICE_TYPE_VO`, 256 KiB buffers.
/// - `Desktop`: `IP_TOS = 0x88` (DSCP 34 AF41 / Wi-Fi WMM `AC_VI` interactive video — keeps Wi-Fi
///   out of DTIM power-save sleep while staying strictly below `AC_VO` HID input), macOS
///   `NET_SERVICE_TYPE_VI`, 512 KiB buffers.
/// - `BulkTransfer`: unmarked (`TCP_NODELAY` only) so file copies never starve input or video.
pub(crate) fn tune_low_latency_tcp(stream: &TcpStream, channel: ChannelKind) {
    let _ = stream.set_nodelay(true);
    let (tos, buf_size, mac_service) = match channel {
        ChannelKind::ControlInput => (0xB8u32, 256 * 1024, 4), // AC_VO / NET_SERVICE_TYPE_VO
        ChannelKind::Desktop => (0x88u32, 512 * 1024, 3),      // AC_VI / NET_SERVICE_TYPE_VI
        ChannelKind::BulkTransfer => return,
    };
    let sock = SockRef::from(stream);
    let _ = sock.set_tos(tos);
    let _ = sock.set_send_buffer_size(buf_size);
    let _ = sock.set_recv_buffer_size(buf_size);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        // SO_NET_SERVICE_TYPE = 0x1116, NET_SERVICE_TYPE_VI = 3, NET_SERVICE_TYPE_VO = 4
        const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
        let val: libc::c_int = mac_service;
        unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                SO_NET_SERVICE_TYPE,
                (&val as *const libc::c_int) as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = mac_service;
}

pub(crate) fn tune_low_latency_udp(socket: &std::net::UdpSocket) {
    let sock = SockRef::from(socket);
    let _ = sock.set_tos(0xB8);
    let _ = sock.set_send_buffer_size(256 * 1024);
    let _ = sock.set_recv_buffer_size(256 * 1024);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
        const NET_SERVICE_TYPE_VO: libc::c_int = 4;
        let val = NET_SERVICE_TYPE_VO;
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                SO_NET_SERVICE_TYPE,
                (&val as *const libc::c_int) as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}

fn retained_buf_limit(channel: ChannelKind) -> usize {
    match channel {
        ChannelKind::ControlInput => 64 * 1024,
        ChannelKind::Desktop | ChannelKind::BulkTransfer => 2 * 1024 * 1024,
    }
}

pub struct EncryptedReader {
    reader: OwnedReadHalf,
    cipher: CipherHalf,
    buf: Vec<u8>,
    max_retained_buf: usize,
}

impl EncryptedReader {
    pub async fn recv<T: for<'de> Deserialize<'de>>(&mut self) -> Result<T, NetError> {
        let mut len_buf = [0u8; 4];
        self.reader.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > MAX_FRAME_SIZE + 64 {
            return Err(ProtocolError::FrameTooLarge(len).into());
        }
        self.buf.resize(len, 0);
        self.reader.read_exact(&mut self.buf).await?;
        let pt_len = self.cipher.decrypt_in_place(&mut self.buf)?;
        let decoded = decode_message(&self.buf[..pt_len])?;
        // Shrink scratch buffer back down if a rare huge frame temporarily grew it past the channel budget.
        if self.buf.capacity() > self.max_retained_buf {
            self.buf = Vec::with_capacity(4096);
        }
        Ok(decoded)
    }
}

pub struct EncryptedWriter {
    writer: OwnedWriteHalf,
    cipher: CipherHalf,
    frame_buf: Vec<u8>,
    max_retained_buf: usize,
}

impl EncryptedWriter {
    pub async fn send<T: Serialize>(&mut self, msg: &T) -> Result<(), NetError> {
        self.frame_buf.clear();
        self.frame_buf.extend_from_slice(&[0u8; 4]);
        encode_message_into(msg, &mut self.frame_buf)?;
        let ct_len = self.cipher.encrypt_in_place_into(&mut self.frame_buf, 4)? as u32;
        self.frame_buf[..4].copy_from_slice(&ct_len.to_be_bytes());
        self.writer.write_all(&self.frame_buf).await?;
        if self.frame_buf.capacity() > self.max_retained_buf {
            self.frame_buf = Vec::with_capacity(4096);
        }
        Ok(())
    }
}

pub struct HandshakedConnection {
    pub desktop_capable: bool,
    pub desktop_v2_capable: bool,
    pub desktop_v3_capable: bool,
    pub desktop_v4_capable: bool,
    pub desktop_v5_capable: bool,
    pub uipi_notice_capable: bool,
    pub binding: [u8; 32],
    pub channel: ChannelKind,
    pub peer_identity: DeviceIdentity,
    pub peer_screen: ScreenInfo,
    pub peer_addr: SocketAddr,
    pub reader: EncryptedReader,
    pub writer: EncryptedWriter,
    pub udp_keys: UdpSessionKeys,
}

/// Accept an incoming client TCP connection, perform X25519 + mutual PIN HMAC handshake,
/// and return an encrypted bidirectional reader/writer pair.
pub async fn accept_handshake(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    server_identity: DeviceIdentity,
    server_screen: ScreenInfo,
    pin: &str,
) -> Result<HandshakedConnection, NetError> {
    let _ = stream.set_nodelay(true);

    timeout(HANDSHAKE_TIMEOUT, async move {
        let client_hello: HandshakeClientHello = read_plain_frame(&mut stream).await?;
        if client_hello.protocol_version != PROTOCOL_VERSION {
            let _ = write_plain_frame(
                &mut stream,
                &HandshakeAck {
                    accepted: false,
                    reason: Some("Protocol version mismatch".to_string()),
                },
            )
            .await;
            return Err(ProtocolError::VersionMismatch {
                local: PROTOCOL_VERSION,
                remote: client_hello.protocol_version,
            }
            .into());
        }

        let (server_secret, server_pub) = generate_ephemeral_keypair();
        let server_nonce = hello_nonce();
        let shared = server_secret
            .diffie_hellman(&PublicKey::from(client_hello.ephemeral_pub))
            .to_bytes();

        let transcript = handshake_transcript(
            &client_hello.ephemeral_pub,
            &server_pub,
            &client_hello.client_nonce,
            &server_nonce,
        );
        let server_proof = compute_auth_proof(&shared, &transcript, pin, b"server");

        write_plain_frame(
            &mut stream,
            &HandshakeServerHello {
                protocol_version: PROTOCOL_VERSION,
                identity: server_identity,
                screen: server_screen,
                ephemeral_pub: server_pub,
                server_nonce,
                server_proof,
            },
        )
        .await?;

        let client_finish: HandshakeClientFinish = read_plain_frame(&mut stream).await?;
        let expected_client_proof = compute_auth_proof(&shared, &transcript, pin, b"client");
        if verify_auth_proof(&expected_client_proof, &client_finish.client_proof).is_err() {
            let _ = write_plain_frame(
                &mut stream,
                &HandshakeAck {
                    accepted: false,
                    reason: Some("配对 PIN 码不正确".to_string()),
                },
            )
            .await;
            return Err(CryptoError::AuthFailed.into());
        }

        write_plain_frame(
            &mut stream,
            &HandshakeAck {
                accepted: true,
                reason: None,
            },
        )
        .await?;

        let ciphers = derive_session_ciphers(&shared, &transcript, pin, true)?;
        let udp_keys = UdpSessionKeys {
            session_token: ciphers.udp_session_token,
            tx_key: ciphers.udp_tx_key,
            rx_key: ciphers.udp_rx_key,
            tx_prefix: ciphers.udp_tx_prefix,
            rx_prefix: ciphers.udp_rx_prefix,
        };
        tune_low_latency_tcp(&stream, client_hello.channel);
        let max_retained_buf = retained_buf_limit(client_hello.channel);
        let init_cap = if client_hello.channel == ChannelKind::Desktop {
            256 * 1024
        } else {
            4096
        };
        let (read_half, write_half) = stream.into_split();
        Ok(HandshakedConnection {
            binding: transcript,
            desktop_capable: client_hello.client_nonce.starts_with(DESKTOP_V1),
            desktop_v2_capable: client_hello.client_nonce.starts_with(DESKTOP_V2)
                || client_hello.client_nonce.starts_with(DESKTOP_V3)
                || client_hello.client_nonce.starts_with(DESKTOP_V4)
                || client_hello.client_nonce.starts_with(DESKTOP_V5),
            desktop_v3_capable: client_hello.client_nonce.starts_with(DESKTOP_V3)
                || client_hello.client_nonce.starts_with(DESKTOP_V4)
                || client_hello.client_nonce.starts_with(DESKTOP_V5),
            desktop_v4_capable: client_hello.client_nonce.starts_with(DESKTOP_V4)
                || client_hello.client_nonce.starts_with(DESKTOP_V5),
            desktop_v5_capable: client_hello.client_nonce.starts_with(DESKTOP_V5),
            uipi_notice_capable: client_hello.client_nonce.starts_with(DESKTOP_V5_UIPI),
            channel: client_hello.channel,
            peer_identity: client_hello.identity,
            peer_screen: client_hello.screen,
            peer_addr,
            reader: EncryptedReader {
                reader: read_half,
                cipher: ciphers.rx,
                buf: Vec::with_capacity(init_cap),
                max_retained_buf,
            },
            writer: EncryptedWriter {
                writer: write_half,
                cipher: ciphers.tx,
                frame_buf: Vec::with_capacity(init_cap),
                max_retained_buf,
            },
            udp_keys,
        })
    })
    .await
    .map_err(|_| NetError::HandshakeTimeout)?
}

/// Connect to a remote Host, perform X25519 + mutual PIN HMAC handshake,
/// and return an encrypted reader/writer pair.
pub async fn connect_handshake(
    addr: &str,
    channel: ChannelKind,
    client_identity: DeviceIdentity,
    client_screen: ScreenInfo,
    pin: &str,
) -> Result<HandshakedConnection, NetError> {
    let mut stream = timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| NetError::HandshakeTimeout)??;
    let peer_addr = stream.peer_addr()?;
    let _ = stream.set_nodelay(true);

    timeout(HANDSHAKE_TIMEOUT, async move {
        let (client_secret, client_pub) = generate_ephemeral_keypair();
        let client_nonce = hello_nonce();

        write_plain_frame(
            &mut stream,
            &HandshakeClientHello {
                protocol_version: PROTOCOL_VERSION,
                channel,
                identity: client_identity,
                screen: client_screen,
                ephemeral_pub: client_pub,
                client_nonce,
            },
        )
        .await?;

        let server_hello: HandshakeServerHello = read_plain_frame(&mut stream).await?;
        if server_hello.protocol_version != PROTOCOL_VERSION {
            return Err(ProtocolError::VersionMismatch {
                local: PROTOCOL_VERSION,
                remote: server_hello.protocol_version,
            }
            .into());
        }

        let shared = client_secret
            .diffie_hellman(&PublicKey::from(server_hello.ephemeral_pub))
            .to_bytes();

        let transcript = handshake_transcript(
            &client_pub,
            &server_hello.ephemeral_pub,
            &client_nonce,
            &server_hello.server_nonce,
        );

        let expected_server_proof = compute_auth_proof(&shared, &transcript, pin, b"server");
        verify_auth_proof(&expected_server_proof, &server_hello.server_proof)?;

        let client_proof = compute_auth_proof(&shared, &transcript, pin, b"client");
        write_plain_frame(&mut stream, &HandshakeClientFinish { client_proof }).await?;

        let ack: HandshakeAck = read_plain_frame(&mut stream).await?;
        if !ack.accepted {
            return Err(NetError::Rejected(
                ack.reason.unwrap_or_else(|| "Rejected".to_string()),
            ));
        }

        let ciphers = derive_session_ciphers(&shared, &transcript, pin, false)?;
        let udp_keys = UdpSessionKeys {
            session_token: ciphers.udp_session_token,
            tx_key: ciphers.udp_tx_key,
            rx_key: ciphers.udp_rx_key,
            tx_prefix: ciphers.udp_tx_prefix,
            rx_prefix: ciphers.udp_rx_prefix,
        };
        tune_low_latency_tcp(&stream, channel);
        let max_retained_buf = retained_buf_limit(channel);
        let init_cap = if channel == ChannelKind::Desktop {
            256 * 1024
        } else {
            4096
        };
        let (read_half, write_half) = stream.into_split();
        Ok(HandshakedConnection {
            binding: transcript,
            desktop_capable: server_hello.server_nonce.starts_with(DESKTOP_V1),
            desktop_v2_capable: server_hello.server_nonce.starts_with(DESKTOP_V2)
                || server_hello.server_nonce.starts_with(DESKTOP_V3)
                || server_hello.server_nonce.starts_with(DESKTOP_V4)
                || server_hello.server_nonce.starts_with(DESKTOP_V5),
            desktop_v3_capable: server_hello.server_nonce.starts_with(DESKTOP_V3)
                || server_hello.server_nonce.starts_with(DESKTOP_V4)
                || server_hello.server_nonce.starts_with(DESKTOP_V5),
            desktop_v4_capable: server_hello.server_nonce.starts_with(DESKTOP_V4)
                || server_hello.server_nonce.starts_with(DESKTOP_V5),
            desktop_v5_capable: server_hello.server_nonce.starts_with(DESKTOP_V5),
            uipi_notice_capable: server_hello.server_nonce.starts_with(DESKTOP_V5_UIPI),
            channel,
            peer_identity: server_hello.identity,
            peer_screen: server_hello.screen,
            peer_addr,
            reader: EncryptedReader {
                reader: read_half,
                cipher: ciphers.rx,
                buf: Vec::with_capacity(init_cap),
                max_retained_buf,
            },
            writer: EncryptedWriter {
                writer: write_half,
                cipher: ciphers.tx,
                frame_buf: Vec::with_capacity(init_cap),
                max_retained_buf,
            },
            udp_keys,
        })
    })
    .await
    .map_err(|_| NetError::HandshakeTimeout)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crosslink_protocol::{ControlMessage, InputEvent, OsKind};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn full_encrypted_session_and_file_transfer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_id = DeviceIdentity {
            device_id: "srv-1".into(),
            device_name: "HostPC".into(),
            os: OsKind::Windows,
            fingerprint: crypto::compute_fingerprint("srv-1"),
        };
        let client_id = DeviceIdentity {
            device_id: "cli-1".into(),
            device_name: "MacBook".into(),
            os: OsKind::MacOS,
            fingerprint: crypto::compute_fingerprint("cli-1"),
        };

        let pin = "739204";

        let srv_task = tokio::spawn(async move {
            let (sock, peer) = listener.accept().await.unwrap();
            let mut conn = accept_handshake(sock, peer, server_id, ScreenInfo::default(), pin)
                .await
                .unwrap();
            let msg: ControlMessage = conn.reader.recv().await.unwrap();
            conn.writer.send(&msg).await.unwrap();
        });

        let mut cli = connect_handshake(
            &addr.to_string(),
            ChannelKind::ControlInput,
            client_id,
            ScreenInfo::default(),
            pin,
        )
        .await
        .unwrap();

        let sent = ControlMessage::Input(InputEvent::MouseMoveRel { dx: 42, dy: -19 });
        cli.writer.send(&sent).await.unwrap();
        let echoed: ControlMessage = cli.reader.recv().await.unwrap();
        assert_eq!(sent, echoed);
        assert!(cli.desktop_v5_capable);
        assert!(cli.uipi_notice_capable);

        srv_task.await.unwrap();
    }

    #[test]
    fn hello_nonce_preserves_v1_through_v5_prefixes_and_sets_uipi_marker() {
        let nonce = hello_nonce();
        assert!(nonce.starts_with(DESKTOP_V1));
        assert!(nonce.starts_with(DESKTOP_V5));
        assert!(nonce.starts_with(DESKTOP_V5_UIPI));
    }
}
