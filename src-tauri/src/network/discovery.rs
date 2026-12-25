use crate::config::Role;
use crate::network::protocol::{DEFAULT_AUDIO_PORT, DEFAULT_DISCOVERY_PORT, MULTICAST_IPV4};
use if_addrs::IfAddr;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeaconPacket {
    pub id: String,
    pub name: String,
    pub os: String,
    pub arch: String,
    pub role: Role,
    pub audio_port: u16,
    pub streaming: bool,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub audio_port: u16,
    pub os: String,
    pub role: Role,
    pub streaming: bool,
    pub manual: bool,
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone)]
struct PeerRecord {
    info: PeerInfo,
    last_seen: Instant,
}

#[derive(Debug, Clone)]
pub struct LocalIdentity {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub audio_port: u16,
    pub streaming: bool,
}

pub struct DiscoveryService {
    identity: Arc<RwLock<LocalIdentity>>,
    peers: Arc<RwLock<HashMap<String, PeerRecord>>>,
    running: Arc<AtomicBool>,
}

impl DiscoveryService {
    pub fn new(identity: LocalIdentity) -> Self {
        Self {
            identity: Arc::new(RwLock::new(identity)),
            peers: Arc::new(RwLock::new(HashMap::new())),
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn update_identity(&self, f: impl FnOnce(&mut LocalIdentity)) {
        let mut id = self.identity.write();
        f(&mut id);
    }

    pub fn add_manual_peer(&self, ip: String, port: Option<u16>) -> Result<PeerInfo, String> {
        let ip_clean = ip.trim().to_string();
        let parsed: Ipv4Addr = ip_clean
            .parse()
            .map_err(|_| "请输入有效的局域网 IPv4 地址（例如 192.168.1.50）".to_string())?;
        let audio_port = port.unwrap_or(DEFAULT_AUDIO_PORT);
        let peer_id = format!("manual-{}", parsed);
        let info = PeerInfo {
            id: peer_id.clone(),
            name: format!("手动设备 ({})", parsed),
            ip: parsed.to_string(),
            audio_port,
            os: "unknown".to_string(),
            role: Role::Receiver,
            streaming: false,
            manual: true,
            last_seen_ms: 0,
        };
        let mut peers = self.peers.write();
        peers.insert(
            peer_id,
            PeerRecord {
                info: info.clone(),
                last_seen: Instant::now(),
            },
        );
        Ok(info)
    }

    pub fn remove_manual_peer(&self, peer_id: &str) {
        let mut peers = self.peers.write();
        if let Some(rec) = peers.get(peer_id) {
            if rec.info.manual {
                peers.remove(peer_id);
            }
        }
    }

    pub fn list_peers(&self) -> Vec<PeerInfo> {
        let now = Instant::now();
        let mut peers = self.peers.write();
        peers.retain(|_, rec| rec.info.manual || now.duration_since(rec.last_seen) < Duration::from_secs(6));
        let mut out: Vec<PeerInfo> = peers
            .values()
            .map(|rec| {
                let mut info = rec.info.clone();
                info.last_seen_ms = now.duration_since(rec.last_seen).as_millis() as u64;
                info
            })
            .collect();
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        out
    }

    pub fn find_peer(&self, peer_id: &str) -> Option<PeerInfo> {
        self.peers.read().get(peer_id).map(|r| r.info.clone())
    }

    pub fn find_peer_by_ip(&self, ip: &str) -> Option<PeerInfo> {
        self.peers
            .read()
            .values()
            .find(|r| r.info.ip == ip)
            .map(|r| r.info.clone())
    }

    pub fn start(&self) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let identity = self.identity.clone();
        let peers = self.peers.clone();
        let running = self.running.clone();

        // Listener thread: receives both multicast and broadcast beacons on port 19820
        let identity_rx = identity.clone();
        let peers_rx = peers.clone();
        let running_rx = running.clone();
        thread::Builder::new()
            .name("netvoice-discovery-rx".into())
            .spawn(move || {
                let socket = match create_discovery_recv_socket() {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("[discovery] failed to bind recv socket: {}", e);
                        return;
                    }
                };
                let mut buf = [0u8; 2048];
                while running_rx.load(Ordering::Relaxed) {
                    match socket.recv_from(&mut buf) {
                        Ok((n, src)) => {
                            let src_ip = match src.ip() {
                                IpAddr::V4(v4) => v4.to_string(),
                                IpAddr::V6(v6) => v6.to_string(),
                            };
                            if let Ok(beacon) = serde_json::from_slice::<BeaconPacket>(&buf[..n]) {
                                let self_id = identity_rx.read().id.clone();
                                if beacon.id == self_id {
                                    continue;
                                }
                                let mut map = peers_rx.write();
                                // If a manual entry existed for this same IP, upgrade/replace it with discovered identity
                                map.retain(|_, rec| !(rec.info.manual && rec.info.ip == src_ip));
                                map.insert(
                                    beacon.id.clone(),
                                    PeerRecord {
                                        info: PeerInfo {
                                            id: beacon.id,
                                            name: beacon.name,
                                            ip: src_ip,
                                            audio_port: beacon.audio_port,
                                            os: beacon.os,
                                            role: beacon.role,
                                            streaming: beacon.streaming,
                                            manual: false,
                                            last_seen_ms: 0,
                                        },
                                        last_seen: Instant::now(),
                                    },
                                );
                            }
                        }
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.kind() == std::io::ErrorKind::TimedOut =>
                        {
                            continue;
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
            })
            .ok();

        // Announcer thread: broadcasts beacon every 1.1s on multicast + all IPv4 LAN broadcasts
        thread::Builder::new()
            .name("netvoice-discovery-tx".into())
            .spawn(move || {
                let socket = match create_discovery_send_socket() {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("[discovery] failed to create send socket: {}", e);
                        return;
                    }
                };
                let mcast_dest = SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::from(MULTICAST_IPV4),
                    DEFAULT_DISCOVERY_PORT,
                ));
                let global_bcast = SocketAddr::V4(SocketAddrV4::new(
                    Ipv4Addr::BROADCAST,
                    DEFAULT_DISCOVERY_PORT,
                ));

                while running.load(Ordering::Relaxed) {
                    let id_snap = identity.read().clone();
                    let pkt = BeaconPacket {
                        id: id_snap.id,
                        name: id_snap.name,
                        os: std::env::consts::OS.to_string(),
                        arch: std::env::consts::ARCH.to_string(),
                        role: id_snap.role,
                        audio_port: id_snap.audio_port,
                        streaming: id_snap.streaming,
                        version: "1.0.0".to_string(),
                    };
                    if let Ok(payload) = serde_json::to_vec(&pkt) {
                        // 1. Send to multicast group
                        let _ = socket.send_to(&payload, mcast_dest);
                        // 2. Send to global broadcast
                        let _ = socket.send_to(&payload, global_bcast);
                        // 3. Send to every IPv4 LAN interface's directed broadcast
                        for bcast_ip in lan_broadcast_addrs() {
                            let dest =
                                SocketAddr::V4(SocketAddrV4::new(bcast_ip, DEFAULT_DISCOVERY_PORT));
                            let _ = socket.send_to(&payload, dest);
                        }
                    }
                    thread::sleep(Duration::from_millis(1100));
                }
            })
            .ok();
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

fn create_discovery_recv_socket() -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    #[cfg(not(windows))]
    {
        let _ = sock.set_reuse_port(true);
    }
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_DISCOVERY_PORT);
    sock.bind(&addr.into())?;
    sock.set_read_timeout(Some(Duration::from_millis(400)))?;

    let mcast = Ipv4Addr::from(MULTICAST_IPV4);
    let _ = sock.join_multicast_v4(&mcast, &Ipv4Addr::UNSPECIFIED);
    for ip in local_ipv4_addrs() {
        let _ = sock.join_multicast_v4(&mcast, &ip);
    }
    Ok(sock.into())
}

fn create_discovery_send_socket() -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_broadcast(true)?;
    sock.set_multicast_ttl_v4(2)?;
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
    sock.bind(&addr.into())?;
    Ok(sock.into())
}

pub fn local_ipv4_addrs() -> Vec<Ipv4Addr> {
    let mut result = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            if let IfAddr::V4(v4) = iface.addr {
                let ip = v4.ip;
                if !ip.is_link_local() && !ip.is_unspecified() {
                    result.push(ip);
                }
            }
        }
    }
    result
}

pub fn primary_local_ip() -> String {
    let addrs = local_ipv4_addrs();
    // Prefer RFC1918 private LAN addresses (192.168.x.x, 10.x.x.x, 172.16-31.x.x)
    if let Some(ip) = addrs.iter().find(|ip| {
        let o = ip.octets();
        (o[0] == 192 && o[1] == 168)
            || o[0] == 10
            || (o[0] == 172 && (16..=31).contains(&o[1]))
    }) {
        return ip.to_string();
    }
    addrs
        .first()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

fn lan_broadcast_addrs() -> Vec<Ipv4Addr> {
    let mut bcasts = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            if let IfAddr::V4(v4) = iface.addr {
                if v4.ip.is_link_local() {
                    continue;
                }
                if let Some(bc) = v4.broadcast {
                    if !bcasts.contains(&bc) {
                        bcasts.push(bc);
                    }
                } else {
                    let ip_u = u32::from(v4.ip);
                    let mask_u = u32::from(v4.netmask);
                    let bc = Ipv4Addr::from(ip_u | !mask_u);
                    if !bcasts.contains(&bc) {
                        bcasts.push(bc);
                    }
                }
            }
        }
    }
    bcasts
}
