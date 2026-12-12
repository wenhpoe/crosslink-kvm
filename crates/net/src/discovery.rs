use crosslink_protocol::{DiscoveryBeacon, DISCOVERY_PORT};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{watch, RwLock};
use tracing::{debug, warn};

const MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 99);
const BEACON_MAGIC: &[u8] = b"XLINK1";

#[derive(Debug, Clone)]
pub struct DiscoveredPeer {
    pub beacon: DiscoveryBeacon,
    pub ip: IpAddr,
    pub last_seen: Instant,
}

/// Detect the primary local LAN IPv4 address for display in the UI.
pub fn local_lan_ipv4() -> String {
    match local_ip_address::local_ip() {
        Ok(ip) => ip.to_string(),
        Err(_) => "127.0.0.1".to_string(),
    }
}

fn create_discovery_socket() -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(not(windows))]
    {
        let _ = socket.set_reuse_port(true);
    }
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;

    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT);
    socket.bind(&bind_addr.into())?;
    let _ = socket.join_multicast_v4(&MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED);
    let _ = socket.set_multicast_loop_v4(false);

    let std_sock: std::net::UdpSocket = socket.into();
    UdpSocket::from_std(std_sock)
}

pub struct DiscoveryService {
    peers: Arc<RwLock<HashMap<String, DiscoveredPeer>>>,
    beacon_tx: watch::Sender<DiscoveryBeacon>,
    shutdown_tx: watch::Sender<bool>,
}

impl DiscoveryService {
    /// Start UDP broadcast + multicast LAN peer discovery.
    /// Returns cleanly even if UDP port binding is restricted (degrades gracefully).
    pub fn start(initial_beacon: DiscoveryBeacon) -> Self {
        let peers: Arc<RwLock<HashMap<String, DiscoveredPeer>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (beacon_tx, beacon_rx) = watch::channel(initial_beacon.clone());
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let peers_clone = peers.clone();
        let self_device_id = initial_beacon.device_id.clone();

        tokio::spawn(async move {
            let socket = match create_discovery_socket() {
                Ok(s) => Arc::new(s),
                Err(err) => {
                    tracing::warn!(target: "crosslink_audit", event = "discovery.bind_failed", error = %err);
                    warn!("LAN discovery UDP socket unavailable on port {DISCOVERY_PORT}: {err}");
                    return;
                }
            };

            // Broadcaster task
            let tx_sock = socket.clone();
            let mut tx_shutdown = shutdown_rx.clone();
            let tx_beacon = beacon_rx.clone();
            tokio::spawn(async move {
                let bcast_target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_PORT));
                let mcast_target = SocketAddr::V4(SocketAddrV4::new(MULTICAST_ADDR, DISCOVERY_PORT));
                let mut ticker = tokio::time::interval(Duration::from_secs(2));
                loop {
                    tokio::select! {
                        _ = tx_shutdown.changed() => {
                            if *tx_shutdown.borrow() {
                                break;
                            }
                        }
                        _ = ticker.tick() => {
                            let beacon = tx_beacon.borrow().clone();
                            if let Ok(json) = serde_json::to_vec(&beacon) {
                                let mut packet = Vec::with_capacity(BEACON_MAGIC.len() + json.len());
                                packet.extend_from_slice(BEACON_MAGIC);
                                packet.extend_from_slice(&json);
                                for target in [bcast_target, mcast_target] {
                                    if tx_sock.send_to(&packet, target).await.is_err() {
                                        tracing::trace!(target: "crosslink_count", discovery_errors = 1u64);
                                    }
                                }
                            }
                        }
                    }
                }
            });

            // Listener + expiration loop
            let mut buf = vec![0u8; 4096];
            let mut cleanup_tick = tokio::time::interval(Duration::from_secs(4));
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = cleanup_tick.tick() => {
                        let now = Instant::now();
                        let mut guard = peers_clone.write().await;
                        guard.retain(|_, p| now.duration_since(p.last_seen) < Duration::from_secs(10));
                    }
                    recv = socket.recv_from(&mut buf) => {
                        match recv {
                            Ok((len, src)) => {
                                if len <= BEACON_MAGIC.len() || &buf[..BEACON_MAGIC.len()] != BEACON_MAGIC {
                                    continue;
                                }
                                if let Ok(beacon) = serde_json::from_slice::<DiscoveryBeacon>(&buf[BEACON_MAGIC.len()..len]) {
                                    if beacon.device_id == self_device_id {
                                        continue;
                                    }
                                    debug!("Discovered peer {} at {}", beacon.device_name, src.ip());
                                    let mut guard = peers_clone.write().await;
                                    guard.insert(
                                        beacon.device_id.clone(),
                                        DiscoveredPeer {
                                            beacon,
                                            ip: src.ip(),
                                            last_seen: Instant::now(),
                                        },
                                    );
                                }
                            }
                            Err(err) => {
                                tracing::trace!(target: "crosslink_count", discovery_errors = 1u64);
                                debug!("Discovery recv error: {err}");
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                        }
                    }
                }
            }
        });

        Self {
            peers,
            beacon_tx,
            shutdown_tx,
        }
    }

    pub fn update_beacon(&self, beacon: DiscoveryBeacon) {
        let _ = self.beacon_tx.send(beacon);
    }

    pub async fn list_peers(&self) -> Vec<DiscoveredPeer> {
        let guard = self.peers.read().await;
        let mut list: Vec<DiscoveredPeer> = guard.values().cloned().collect();
        list.sort_by(|a, b| a.beacon.device_name.cmp(&b.beacon.device_name));
        list
    }

    pub fn peers_handle(&self) -> impl std::future::Future<Output = Vec<DiscoveredPeer>> + Send {
        let peers = self.peers.clone();
        async move {
            let guard = peers.read().await;
            let mut list: Vec<DiscoveredPeer> = guard.values().cloned().collect();
            list.sort_by(|a, b| a.beacon.device_name.cmp(&b.beacon.device_name));
            list
        }
    }

    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

impl Drop for DiscoveryService {
    fn drop(&mut self) {
        self.stop();
    }
}
