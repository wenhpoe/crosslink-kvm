use crate::crypto::UdpDatagramCipher;
use crate::NetError;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// RFC 6479 / WireGuard-style 64-packet sliding anti-replay window.
/// Prevents replay attacks while tolerating minor UDP reordering between concurrent senders
/// (e.g., mouse router + anti-DTIM ping task, or audio capture thread + pong echo thread)
/// and Wi-Fi 802.11 A-MPDU reordering.
#[derive(Debug, Default)]
struct ReplayWindow {
    max_seq: u64,
    bitmap: u64,
}

impl ReplayWindow {
    /// Fast pre-decrypt check: returns `true` if `seq` is definitely a replay or too old.
    #[inline]
    fn is_replay(&self, seq: u64) -> bool {
        if seq == 0 {
            return true;
        }
        if seq > self.max_seq {
            return false;
        }
        let diff = self.max_seq - seq;
        if diff >= 64 {
            return true;
        }
        (self.bitmap & (1u64 << diff)) != 0
    }

    /// Post-AEAD-authentication commit: updates the window only for authentic packets.
    #[inline]
    fn record(&mut self, seq: u64) {
        if seq == 0 {
            return;
        }
        if seq > self.max_seq {
            let shift = seq - self.max_seq;
            if shift > 1 && self.max_seq != 0 {
                tracing::trace!(target: "crosslink_count", udp_gap = shift - 1);
            }
            if shift >= 64 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.max_seq = seq;
        } else {
            tracing::trace!(target: "crosslink_count", udp_reordered = 1u64);
            let diff = self.max_seq - seq;
            if diff < 64 {
                self.bitmap |= 1u64 << diff;
            }
        }
    }
}

const HEADER_LEN: usize = 16; // 8-byte session_token + 8-byte BE seq
const AEAD_TAG_LEN: usize = 16;
const MAX_PACKET_LEN: usize = 1500;
const MAX_AUDIO_SAMPLES_PER_PKT: usize = 640; // 320 stereo frames (~6.6ms @ 48kHz) -> 1280B PCM + 36B overhead < 1472B MTU

const TAG_REGISTER: u8 = 0x01;
const TAG_REGISTER_ACK: u8 = 0x02;
const TAG_MOUSE_REL: u8 = 0x03;
const TAG_AUDIO_PCM: u8 = 0x04;
const TAG_UDP_PING: u8 = 0x05;
const TAG_UDP_PONG: u8 = 0x06;

/// Session-derived keys for the encrypted UDP Fast-Lane (mouse + LAN audio bridge).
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
    rx_window: Mutex<ReplayWindow>,
    remote_addr: RwLock<Option<SocketAddr>>,
    active: AtomicBool,
    focused: AtomicBool,
    epoch: Instant,
    /// EWMA-smoothed RTT in 0.1 ms units (0 = no UDP pong received yet; >= 1 = valid sample).
    rtt_tenths_ms: AtomicU64,
}

impl UdpPeerHandle {
    /// Returns true once the peer has completed encrypted UDP registration.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Track whether the Host cursor currently resides on this peer so the anti-DTIM Wi-Fi
    /// keepalive switches to 90ms active cadence only while controlling the peer.
    #[inline]
    pub fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Ordering::Release);
    }

    #[inline]
    pub fn is_focused(&self) -> bool {
        self.focused.load(Ordering::Acquire)
    }

    /// Returns the EWMA-smoothed wire-level UDP RTT in milliseconds (unaffected by TCP HoL/RTO).
    #[inline]
    pub fn rtt_ms(&self) -> Option<u64> {
        let tenths = self.rtt_tenths_ms.load(Ordering::Acquire);
        if tenths == 0 {
            None
        } else {
            Some((tenths + 5) / 10)
        }
    }

    /// Send an encrypted 41-byte UDP micro-ping to measure true wire RTT and prevent
    /// macOS Apple Silicon Wi-Fi 802.11 DTIM power-save sleep (100-200ms stalls).
    #[inline]
    pub fn send_ping(&self) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        let addr = match self.remote_addr.read().ok().and_then(|g| *g) {
            Some(a) => a,
            None => return false,
        };
        let sent_us = self.epoch.elapsed().as_micros() as u64;
        let seq = self.tx_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let mut plaintext = [0u8; 9];
        plaintext[0] = TAG_UDP_PING;
        plaintext[1..9].copy_from_slice(&sent_us.to_be_bytes());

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
        self.socket.send_to(&packet, addr)
            .inspect_err(|_| tracing::trace!(target: "crosslink_count", udp_send_failed = 1u64))
            .is_ok()
    }

    fn record_pong(&self, sent_us: u64) {
        let now_us = self.epoch.elapsed().as_micros() as u64;
        if now_us < sent_us {
            return;
        }
        let rtt_us = now_us - sent_us;
        // Ignore bogus samples from OS sleep/wake (> 10s).
        if rtt_us > 10_000_000 {
            return;
        }
        let sample_tenths = ((rtt_us + 50) / 100).max(1);
        let prev = self.rtt_tenths_ms.load(Ordering::Acquire);
        let smoothed = if prev == 0 {
            sample_tenths
        } else if sample_tenths < prev {
            // Fast recovery when Wi-Fi wakes up from a spike.
            ((prev + sample_tenths) / 2).max(1)
        } else {
            // Smooth EWMA (75% history, 25% new sample) to absorb isolated Wi-Fi jitter.
            ((prev * 3 + sample_tenths + 2) / 4).max(1)
        };
        self.rtt_tenths_ms.store(smoothed, Ordering::Release);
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

        self.socket.send_to(&packet, addr)
            .inspect_err(|_| tracing::trace!(target: "crosslink_count", udp_send_failed = 1u64))
            .is_ok()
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

/// Host-side UDP Fast-Lane multiplexer (mouse fast-lane + encrypted LAN audio bridge receiver).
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
        Self::bind_with_audio(port, on_peer_ready, |_, _, _, _| {})
    }

    pub fn bind_with_audio<FReady, FAudio>(
        port: u16,
        on_peer_ready: FReady,
        on_audio_pcm: FAudio,
    ) -> Result<Self, NetError>
    where
        FReady: Fn(String) + Send + Sync + 'static,
        FAudio: Fn(&str, u32, u8, &[i16]) + Send + Sync + 'static,
    {
        let socket = UdpSocket::bind(format!("0.0.0.0:{port}"))?;
        crate::tune_low_latency_udp(&socket);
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
        let on_audio = Arc::new(on_audio_pcm);

        std::thread::Builder::new()
            .name("crosslink-udp-fast-host".into())
            .spawn(move || {
                let mut buf = [0u8; MAX_PACKET_LEN];
                let mut pt = [0u8; MAX_PACKET_LEN];
                let mut pcm_scratch = [0i16; MAX_AUDIO_SAMPLES_PER_PKT];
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

                    if peer
                        .rx_window
                        .lock()
                        .map(|w| w.is_replay(seq))
                        .unwrap_or(true)
                    {
                        tracing::trace!(target: "crosslink_count", udp_rejected = 1u64);
                        continue;
                    }

                    let Ok(pt_len) = peer.rx_cipher.decrypt_seq_into(seq, &buf[HEADER_LEN..n], &mut pt) else {
                        tracing::trace!(target: "crosslink_count", udp_rejected = 1u64);
                        continue;
                    };
                    if pt_len == 0 {
                        continue;
                    }
                    if let Ok(mut w) = peer.rx_window.lock() {
                        if w.is_replay(seq) {
                            tracing::trace!(target: "crosslink_count", udp_rejected = 1u64);
                            continue;
                        }
                        w.record(seq);
                    }

                    match pt[0] {
                        TAG_REGISTER => {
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
                        TAG_AUDIO_PCM if pt_len >= 4 => {
                            let channels = pt[1].clamp(1, 2);
                            let sr_div100 = u16::from_be_bytes([pt[2], pt[3]]) as u32;
                            let sample_rate = sr_div100 * 100;
                            let pcm_bytes = &pt[4..pt_len];
                            let sample_count = (pcm_bytes.len() / 2).min(MAX_AUDIO_SAMPLES_PER_PKT);
                            if sample_count > 0 && sample_rate >= 8000 {
                                for i in 0..sample_count {
                                    pcm_scratch[i] =
                                        i16::from_le_bytes([pcm_bytes[i * 2], pcm_bytes[i * 2 + 1]]);
                                }
                                tracing::trace!(target: "crosslink_count", audio_received = 1u64);
                                (on_audio)(
                                    &peer.device_id,
                                    sample_rate,
                                    channels,
                                    &pcm_scratch[..sample_count],
                                );
                            }
                        }
                        TAG_UDP_PONG if pt_len == 9 => {
                            let sent_us = u64::from_be_bytes(pt[1..9].try_into().unwrap());
                            peer.record_pong(sent_us);
                        }
                        _ => {}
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
            rx_window: Mutex::new(ReplayWindow::default()),
            remote_addr: RwLock::new(None),
            active: AtomicBool::new(false),
            focused: AtomicBool::new(false),
            epoch: Instant::now(),
            rtt_tenths_ms: AtomicU64::new(0),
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

/// Client-side UDP Fast-Lane handle: receives zero-hop mouse deltas from Host AND streams
/// encrypted lossless 48kHz stereo PCM audio frames back to Host's LAN Audio Bridge mixer.
pub struct UdpFastClient {
    socket: Arc<UdpSocket>,
    token: [u8; 8],
    tx_cipher: Arc<UdpDatagramCipher>,
    tx_seq: Arc<AtomicU64>,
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
        crate::tune_low_latency_udp(&socket);
        socket.connect(host_udp_addr)?;
        let _ = socket.set_read_timeout(Some(Duration::from_millis(100)));

        let socket = Arc::new(socket);
        let tx_cipher = Arc::new(UdpDatagramCipher::new(keys.tx_key, keys.tx_prefix));
        let tx_seq = Arc::new(AtomicU64::new(0));
        let active = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));

        let rx_socket = Arc::clone(&socket);
        let rx_tx_cipher = Arc::clone(&tx_cipher);
        let rx_tx_seq = Arc::clone(&tx_seq);
        let rx_active = Arc::clone(&active);
        let rx_stop = Arc::clone(&stop);

        std::thread::Builder::new()
            .name("crosslink-udp-fast-client".into())
            .spawn(move || {
                let rx_cipher = UdpDatagramCipher::new(keys.rx_key, keys.rx_prefix);
                let mut rx_window = ReplayWindow::default();

                let send_register = || {
                    let seq = rx_tx_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    let plaintext = [TAG_REGISTER];
                    let mut packet = [0u8; HEADER_LEN + 1 + AEAD_TAG_LEN];
                    packet[..8].copy_from_slice(&keys.session_token);
                    packet[8..16].copy_from_slice(&seq.to_be_bytes());
                    if rx_tx_cipher
                        .encrypt_seq_into(seq, &plaintext, &mut packet[HEADER_LEN..])
                        .is_ok()
                    {
                        let _ = rx_socket.send(&packet);
                    }
                };

                send_register();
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
                        send_register();
                        last_reg_sent = Instant::now();
                    }

                    let n = match rx_socket.recv(&mut buf) {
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
                    if rx_window.is_replay(seq) {
                        tracing::trace!(target: "crosslink_count", udp_rejected = 1u64);
                        continue;
                    }

                    let Ok(pt_len) = rx_cipher.decrypt_seq_into(seq, &buf[HEADER_LEN..n], &mut pt) else {
                        tracing::trace!(target: "crosslink_count", udp_rejected = 1u64);
                        continue;
                    };
                    if pt_len == 0 {
                        continue;
                    }
                    rx_window.record(seq);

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
                            tracing::trace!(target: "crosslink_count", mouse_udp = 1u64);
                            on_mouse_rel(dx, dy);
                        }
                        TAG_UDP_PING if pt_len == 9 => {
                            if !rx_active.swap(true, Ordering::Release) {
                                on_ready();
                            }
                            // Echo TAG_UDP_PONG immediately inside this real-time OS thread (0 Tokio hops).
                            let pong_seq = rx_tx_seq.fetch_add(1, Ordering::Relaxed) + 1;
                            let mut pong_pt = [0u8; 9];
                            pong_pt[0] = TAG_UDP_PONG;
                            pong_pt[1..9].copy_from_slice(&pt[1..9]);
                            let mut pong_pkt = [0u8; HEADER_LEN + 9 + AEAD_TAG_LEN];
                            pong_pkt[..8].copy_from_slice(&keys.session_token);
                            pong_pkt[8..16].copy_from_slice(&pong_seq.to_be_bytes());
                            if rx_tx_cipher
                                .encrypt_seq_into(pong_seq, &pong_pt, &mut pong_pkt[HEADER_LEN..])
                                .is_ok()
                            {
                                let _ = rx_socket.send(&pong_pkt);
                            }
                        }
                        _ => {}
                    }
                }
            })
            .map_err(NetError::Io)?;

        Ok(Self {
            socket,
            token: keys.session_token,
            tx_cipher,
            tx_seq,
            active,
            stop,
        })
    }

    /// Zero-allocation encrypted transmission of PCM audio chunks over the UDP Fast-Lane.
    /// Automatically splits slices larger than `MAX_AUDIO_SAMPLES_PER_PKT` into MTU-safe packets.
    pub fn send_audio_pcm(&self, sample_rate: u32, channels: u8, samples: &[i16]) -> bool {
        if samples.is_empty() || !self.active.load(Ordering::Acquire) {
            return false;
        }
        let sr_div100 = ((sample_rate / 100).min(u16::MAX as u32)) as u16;
        let sr_bytes = sr_div100.to_be_bytes();
        let mut pt = [0u8; 4 + MAX_AUDIO_SAMPLES_PER_PKT * 2];
        let mut packet = [0u8; HEADER_LEN + 4 + MAX_AUDIO_SAMPLES_PER_PKT * 2 + AEAD_TAG_LEN];

        let mut all_ok = true;
        for chunk in samples.chunks(MAX_AUDIO_SAMPLES_PER_PKT) {
            let pt_len = 4 + chunk.len() * 2;
            pt[0] = TAG_AUDIO_PCM;
            pt[1] = channels.clamp(1, 2);
            pt[2] = sr_bytes[0];
            pt[3] = sr_bytes[1];
            for (i, &s) in chunk.iter().enumerate() {
                let le = s.to_le_bytes();
                pt[4 + i * 2] = le[0];
                pt[4 + i * 2 + 1] = le[1];
            }

            let seq = self.tx_seq.fetch_add(1, Ordering::Relaxed) + 1;
            packet[..8].copy_from_slice(&self.token);
            packet[8..16].copy_from_slice(&seq.to_be_bytes());
            if let Ok(ct_len) =
                self.tx_cipher
                    .encrypt_seq_into(seq, &pt[..pt_len], &mut packet[HEADER_LEN..])
            {
                if self.socket.send(&packet[..HEADER_LEN + ct_len]).is_err() {
                    all_ok = false;
                }
            } else {
                all_ok = false;
            }
        }
        all_ok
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
    use x25519_dalek::PublicKey;

    #[test]
    fn udp_fast_lane_mouse_and_audio_roundtrip() {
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
        let received_audio = Arc::new(Mutex::new(Vec::<i16>::new()));
        let audio_cb = Arc::clone(&received_audio);

        let host = UdpFastHost::bind_with_audio(
            0,
            move |_| {
                host_ready_cb.store(true, Ordering::SeqCst);
            },
            move |peer_id, sr, ch, samples| {
                assert_eq!(peer_id, "mac-client");
                assert_eq!(sr, 48000);
                assert_eq!(ch, 2);
                audio_cb.lock().unwrap().extend_from_slice(samples);
            },
        )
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

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && (!peer_handle.is_active() || !client.is_active()) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(peer_handle.is_active());
        assert!(client.is_active());
        assert!(host_ready.load(Ordering::SeqCst));
        assert!(cli_ready.load(Ordering::SeqCst));

        // Mouse Host -> Client
        assert!(peer_handle.send_mouse_rel(12, -5));
        assert!(peer_handle.send_mouse_rel(-3, 27));

        // UDP micro-ping / anti-DTIM RTT measurement
        peer_handle.set_focused(true);
        assert!(peer_handle.is_focused());
        assert!(peer_handle.send_ping());

        // Audio Client -> Host
        let pcm: Vec<i16> = (0..480).map(|i| ((i as i32 * 37) - 8000) as i16).collect();
        assert!(client.send_audio_pcm(48000, 2, &pcm));

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && (received.lock().unwrap().len() < 2
                || received_audio.lock().unwrap().len() < 480
                || peer_handle.rtt_ms().is_none())
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*received.lock().unwrap(), vec![(12, -5), (-3, 27)]);
        assert_eq!(*received_audio.lock().unwrap(), pcm);
        assert!(peer_handle.rtt_ms().unwrap() < 100);

        client.stop();
        host.stop();
    }

    #[test]
    fn replay_window_tolerates_reordering_and_blocks_duplicates() {
        let mut w = ReplayWindow::default();
        assert!(w.is_replay(0));
        assert!(!w.is_replay(3));
        w.record(3);
        assert!(w.is_replay(3));
        // Out-of-order seq 2 arrives right after seq 3 (e.g. concurrent audio + pong)
        assert!(!w.is_replay(2));
        w.record(2);
        assert!(w.is_replay(2));
        // Advance far ahead and verify old packets outside 64-packet window are rejected
        assert!(!w.is_replay(100));
        w.record(100);
        assert!(w.is_replay(36)); // diff = 64 -> expired
        assert!(!w.is_replay(37)); // diff = 63 -> still inside window
        w.record(37);
        assert!(w.is_replay(37));
    }
}
