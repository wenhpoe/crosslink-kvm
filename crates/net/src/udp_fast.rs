use crate::crypto::UdpDatagramCipher;
use crate::NetError;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

const HEADER_LEN: usize = 16; // 8-byte session_token + 8-byte BE seq
const AEAD_TAG_LEN: usize = 16;
const MAX_PACKET_LEN: usize = 64;

const TAG_REGISTER: u8 = 0x01;
const TAG_REGISTER_ACK: u8 = 0x02;
const TAG_MOUSE_REL: u8 = 0x03;

/// Session-derived keys for the encrypted UDP Fast-Lane.
#[derive(Debug, Clone, Copy)]
pub struct UdpSessionKeys {
    pub session_token: [u8; 8],
    pub tx_key: [u8; 32],
    pub rx_key: [u8; 32],
    pub tx_prefix: [u8; 4],
    pub rx_prefix: [u8; 4],
}

/// Direct lock-minimal handle held by the Host input router for a connected peer.
pub struct UdpPeerHandle {
    pub device_id: String,
    pub token: [u8; 8],
    socket: Arc<UdpSocket>,
    tx_cipher: UdpDatagramCipher,
    rx_cipher: UdpDatagramCipher,
    tx_seq: AtomicU64,
    last_rx_seq: AtomicU64,
    remote_addr: RwLock<Option<SocketAddr>>,
    active: AtomicBool,
}

impl UdpPeerHandle {
    /// Returns true once the peer has completed encrypted UDP registration.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Zero-allocation, synchronous encrypted UDP transmission of relative mouse movement.
    /// Returns `false` if UDP fast-lane is not yet active (caller should fall back to TCP).
    #[inline]
    pub fn send_mouse_rel(&self, dx: i32, dy: i32) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        let addr = match self.remote_addr.read().ok().and_then(|g| *g) {
            Some(a) => a,
            None => return false,
        };

        let seq = self.tx_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let mut plaintext = [0u8; 9];
        plaintext[0] = TAG_MOUSE_REL;
        plaintext[1..5].copy_from_slice(&dx.to_be_bytes());
        plaintext[5..9].copy_from_slice(&dy.to_be_bytes());

        let mut packet = [0u8; HEADER_LEN + 9 + AEAD_TAG_LEN];
        packet[..8].copy_from_slice(&self.token);
        packet[8..16].copy_from_slice(&seq.to_be_bytes());

        if self
            .tx_cipher
            .encrypt_seq_into(seq, &plaintext, &mut packet[HEADER_LEN..])
            .is_err()
        {
            return false;
        }

        self.socket.send_to(&packet, addr).is_ok()
    }

    fn send_register_ack(&self, addr: SocketAddr) {
        let seq = self.tx_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let plaintext = [TAG_REGISTER_ACK];
        let mut packet = [0u8; HEADER_LEN + 1 + AEAD_TAG_LEN];
        packet[..8].copy_from_slice(&self.token);
        packet[8..16].copy_from_slice(&seq.to_be_bytes());
        if self
            .tx_cipher
            .encrypt_seq_into(seq, &plaintext, &mut packet[HEADER_LEN..])
            .is_ok()
        {
            let _ = self.socket.send_to(&packet, addr);
        }
    }
}

/// Host-side UDP Fast-Lane multiplexer (shares the same port number as TCP Host listener,
/// since UDP and TCP have separate port namespaces).
pub struct UdpFastHost {
    socket: Arc<UdpSocket>,
    peers: Arc<RwLock<HashMap<[u8; 8], Arc<UdpPeerHandle>>>>,
    stop: Arc<AtomicBool>,
    local_port: u16,
}

impl UdpFastHost {
    pub fn bind<F>(port: u16, on_peer_ready: F) -> Result<Self, NetError>
    where
        F: Fn(String) + Send + Sync + 'static,
    {
        let socket = UdpSocket::bind(format!("0.0.0.0:{port}"))?;
        let local_port = socket.local_addr()?.port();
        let _ = socket.set_read_timeout(Some(Duration::from_millis(120)));

        let socket = Arc::new(socket);
        let peers: Arc<RwLock<HashMap<[u8; 8], Arc<UdpPeerHandle>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let rx_socket = Arc::clone(&socket);
        let rx_peers = Arc::clone(&peers);
        let rx_stop = Arc::clone(&stop);
        let on_ready = Arc::new(on_peer_ready);

        std::thread::Builder::new()
            .name("crosslink-udp-fast-host".into())
            .spawn(move || {
                let mut buf = [0u8; MAX_PACKET_LEN];
                let mut pt = [0u8; MAX_PACKET_LEN];
                while !rx_stop.load(Ordering::Relaxed) {
                    let (n, src) = match rx_socket.recv_from(&mut buf) {
                        Ok(res) => res,
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::WouldBlock
                                    | ErrorKind::TimedOut
                                    | ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => {
                            if rx_stop.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                    };

                    if n <= HEADER_LEN + AEAD_TAG_LEN {
                        continue;
                    }

                    let mut token = [0u8; 8];
                    token.copy_from_slice(&buf[..8]);
                    let seq = u64::from_be_bytes(buf[8..16].try_into().unwrap());

                    let peer = rx_peers
                        .read()
                        .ok()
                        .and_then(|map| map.get(&token).cloned());
                    let Some(peer) = peer else {
                        continue;
                    };

                    let last = peer.last_rx_seq.load(Ordering::Relaxed);
                    if seq <= last {
                        continue;
                    }

                    let Ok(pt_len) = peer.rx_cipher.decrypt_seq_into(seq, &buf[HEADER_LEN..n], &mut pt) else {
                        continue;
                    };
                    if pt_len == 0 {
                        continue;
                    }
                    peer.last_rx_seq.store(seq, Ordering::Relaxed);

                    if pt[0] == TAG_REGISTER {
                        if let Ok(mut addr_guard) = peer.remote_addr.write() {
                            *addr_guard = Some(src);
                        }
                        let was_active = peer.active.swap(true, Ordering::Release);
                        peer.send_register_ack(src);
                        if !was_active {
                            tracing::info!(
                                "UDP Fast-Lane activated for peer {} at {}",
                                peer.device_id,
                                src
                            );
                            (on_ready)(peer.device_id.clone());
                        }
                    }
                }
            })
            .map_err(NetError::Io)?;

        Ok(Self {
            socket,
            peers,
            stop,
            local_port,
        })
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn register_peer(&self, device_id: String, keys: UdpSessionKeys) -> Arc<UdpPeerHandle> {
        let handle = Arc::new(UdpPeerHandle {
            device_id,
            token: keys.session_token,
            socket: Arc::clone(&self.socket),
            tx_cipher: UdpDatagramCipher::new(keys.tx_key, keys.tx_prefix),
            rx_cipher: UdpDatagramCipher::new(keys.rx_key, keys.rx_prefix),
            tx_seq: AtomicU64::new(0),
            last_rx_seq: AtomicU64::new(0),
            remote_addr: RwLock::new(None),
            active: AtomicBool::new(false),
        });
        if let Ok(mut map) = self.peers.write() {
            map.insert(keys.session_token, Arc::clone(&handle));
        }
        handle
    }

    pub fn unregister_peer(&self, token: &[u8; 8]) {
        if let Ok(mut map) = self.peers.write() {
            map.remove(token);
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for UdpFastHost {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Client-side UDP Fast-Lane receiver. Performs encrypted NAT/port registration with the Host
/// and dispatches decrypted `MouseMoveRel` deltas synchronously on a dedicated OS thread
/// with zero Tokio scheduling hops.
pub struct UdpFastClient {
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl UdpFastClient {
    pub fn start<FMove, FReady>(
        host_udp_addr: SocketAddr,
        keys: UdpSessionKeys,
        on_mouse_rel: FMove,
        on_ready: FReady,
    ) -> Result<Self, NetError>
    where
        FMove: Fn(i32, i32) + Send + 'static,
        FReady: Fn() + Send + 'static,
    {
        let bind_addr = if host_udp_addr.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(bind_addr)?;
        socket.connect(host_udp_addr)?;
        let _ = socket.set_read_timeout(Some(Duration::from_millis(100)));

        let active = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));

        let rx_active = Arc::clone(&active);
        let rx_stop = Arc::clone(&stop);

        std::thread::Builder::new()
            .name("crosslink-udp-fast-client".into())
            .spawn(move || {
                let tx_cipher = UdpDatagramCipher::new(keys.tx_key, keys.tx_prefix);
                let rx_cipher = UdpDatagramCipher::new(keys.rx_key, keys.rx_prefix);
                let mut tx_seq: u64 = 0;
                let mut last_rx_seq: u64 = 0;

                let send_register = |seq_counter: &mut u64| {
                    *seq_counter += 1;
                    let seq = *seq_counter;
                    let plaintext = [TAG_REGISTER];
                    let mut packet = [0u8; HEADER_LEN + 1 + AEAD_TAG_LEN];
                    packet[..8].copy_from_slice(&keys.session_token);
                    packet[8..16].copy_from_slice(&seq.to_be_bytes());
                    if tx_cipher
                        .encrypt_seq_into(seq, &plaintext, &mut packet[HEADER_LEN..])
                        .is_ok()
                    {
                        let _ = socket.send(&packet);
                    }
                };

                send_register(&mut tx_seq);
                let mut last_reg_sent = Instant::now();

                let mut buf = [0u8; MAX_PACKET_LEN];
                let mut pt = [0u8; MAX_PACKET_LEN];

                while !rx_stop.load(Ordering::Relaxed) {
                    let interval = if rx_active.load(Ordering::Relaxed) {
                        Duration::from_secs(5)
                    } else {
                        Duration::from_millis(200)
                    };
                    if last_reg_sent.elapsed() >= interval {
                        send_register(&mut tx_seq);
                        last_reg_sent = Instant::now();
                    }

                    let n = match socket.recv(&mut buf) {
                        Ok(n) => n,
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::WouldBlock
                                    | ErrorKind::TimedOut
                                    | ErrorKind::Interrupted
                                    | ErrorKind::ConnectionReset
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => {
                            if rx_stop.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                    };

                    if n <= HEADER_LEN + AEAD_TAG_LEN {
                        continue;
                    }
                    if buf[..8] != keys.session_token {
                        continue;
                    }
                    let seq = u64::from_be_bytes(buf[8..16].try_into().unwrap());
                    if seq <= last_rx_seq {
                        continue;
                    }

                    let Ok(pt_len) = rx_cipher.decrypt_seq_into(seq, &buf[HEADER_LEN..n], &mut pt) else {
                        continue;
                    };
                    if pt_len == 0 {
                        continue;
                    }
                    last_rx_seq = seq;

                    match pt[0] {
                        TAG_REGISTER_ACK => {
                            if !rx_active.swap(true, Ordering::Release) {
                                tracing::info!("UDP Fast-Lane connected to host {}", host_udp_addr);
                                on_ready();
                            }
                        }
                        TAG_MOUSE_REL if pt_len == 9 => {
                            if !rx_active.swap(true, Ordering::Release) {
                                on_ready();
                            }
                            let dx = i32::from_be_bytes(pt[1..5].try_into().unwrap());
                            let dy = i32::from_be_bytes(pt[5..9].try_into().unwrap());
                            on_mouse_rel(dx, dy);
                        }
                        _ => {}
                    }
                }
            })
            .map_err(NetError::Io)?;

        Ok(Self { active, stop })
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for UdpFastClient {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{
        derive_session_ciphers, generate_ephemeral_keypair, handshake_transcript, random_nonce32,
    };
    use std::sync::Mutex;
    use x25519_dalek::PublicKey;

    #[test]
    fn udp_fast_lane_roundtrip_and_registration() {
        let (c_sec, c_pub) = generate_ephemeral_keypair();
        let (_s_sec, s_pub) = generate_ephemeral_keypair();
        let c_nonce = random_nonce32();
        let s_nonce = random_nonce32();
        let shared = c_sec.diffie_hellman(&PublicKey::from(s_pub)).to_bytes();
        let transcript = handshake_transcript(&c_pub, &s_pub, &c_nonce, &s_nonce);

        let srv_ciphers = derive_session_ciphers(&shared, &transcript, "123456", true).unwrap();
        let cli_ciphers = derive_session_ciphers(&shared, &transcript, "123456", false).unwrap();

        let srv_keys = UdpSessionKeys {
            session_token: srv_ciphers.udp_session_token,
            tx_key: srv_ciphers.udp_tx_key,
            rx_key: srv_ciphers.udp_rx_key,
            tx_prefix: srv_ciphers.udp_tx_prefix,
            rx_prefix: srv_ciphers.udp_rx_prefix,
        };
        let cli_keys = UdpSessionKeys {
            session_token: cli_ciphers.udp_session_token,
            tx_key: cli_ciphers.udp_tx_key,
            rx_key: cli_ciphers.udp_rx_key,
            tx_prefix: cli_ciphers.udp_tx_prefix,
            rx_prefix: cli_ciphers.udp_rx_prefix,
        };

        let host_ready = Arc::new(AtomicBool::new(false));
        let host_ready_cb = Arc::clone(&host_ready);
        let host = UdpFastHost::bind(0, move |_| {
            host_ready_cb.store(true, Ordering::SeqCst);
        })
        .unwrap();
        let port = host.local_port();
        let peer_handle = host.register_peer("mac-client".into(), srv_keys);

        let received = Arc::new(Mutex::new(Vec::<(i32, i32)>::new()));
        let received_cb = Arc::clone(&received);
        let cli_ready = Arc::new(AtomicBool::new(false));
        let cli_ready_cb = Arc::clone(&cli_ready);

        let client = UdpFastClient::start(
            format!("127.0.0.1:{port}").parse().unwrap(),
            cli_keys,
            move |dx, dy| {
                received_cb.lock().unwrap().push((dx, dy));
            },
            move || {
                cli_ready_cb.store(true, Ordering::SeqCst);
            },
        )
        .unwrap();

        // Wait for UDP registration handshake.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && (!peer_handle.is_active() || !client.is_active()) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(peer_handle.is_active());
        assert!(client.is_active());
        assert!(host_ready.load(Ordering::SeqCst));
        assert!(cli_ready.load(Ordering::SeqCst));

        // Send relative mouse moves over encrypted UDP Fast-Lane.
        assert!(peer_handle.send_mouse_rel(12, -5));
        assert!(peer_handle.send_mouse_rel(-3, 27));

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && received.lock().unwrap().len() < 2 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*received.lock().unwrap(), vec![(12, -5), (-3, 27)]);

        client.stop();
        host.stop();
    }
}
