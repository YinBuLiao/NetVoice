use crate::audio::dsp::{compute_stereo_levels, SoftLimiter};
use crate::audio::jitter::AdaptiveJitterBuffer;
use crate::audio::{
    list_input_devices, list_output_devices, start_capture, start_playback, AudioDeviceInfo,
    CaptureHandle, PlaybackHandle, SharedAudioLevels,
};
use crate::config::{AppConfig, BoostMode, LatencyPreset, Role};
use crate::network::discovery::{primary_local_ip, DiscoveryService, LocalIdentity, PeerInfo};
use crate::network::protocol::{
    decode_header, decode_i16_le_to_f32, decode_ping, decode_pong, encode_f32_to_i16_le,
    encode_header, encode_ping, encode_pong, encode_stop, hash_device_id, PacketHeader,
    PongPayload, DEFAULT_CHANNELS, DEFAULT_SAMPLE_RATE, FLAG_STEREO, HEADER_SIZE, PACKET_AUDIO,
    PACKET_PING, PACKET_PONG, PACKET_STOP,
};
use crossbeam_channel::{bounded, RecvTimeoutError};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub config: AppConfig,
    pub local_ip: String,
    pub os: String,
    pub peers: Vec<PeerInfo>,
    pub input_devices: Vec<AudioDeviceInfo>,
    pub output_devices: Vec<AudioDeviceInfo>,
    pub streaming: bool,
    pub connected: bool,
    pub active_peer_id: Option<String>,
    pub active_peer_name: Option<String>,
    pub active_peer_ip: Option<String>,
    pub level_l: f32,
    pub level_r: f32,
    pub peak_db: f32,
    pub rtt_ms: f32,
    pub buffer_ms: f32,
    pub estimated_total_ms: f32,
    pub packet_loss_pct: f32,
    pub bitrate_kbps: u32,
    pub status_message: String,
    pub error_message: Option<String>,
}

struct RuntimeMetrics {
    rtt_ms: f32,
    remote_buffer_ms: f32,
    packet_loss_pct: f32,
    bitrate_kbps: u32,
    connected: bool,
    active_peer_id: Option<String>,
    active_peer_name: Option<String>,
    active_peer_ip: Option<String>,
    status_message: String,
    error_message: Option<String>,
    last_rx_packet: Option<Instant>,
    last_pong: Option<Instant>,
}

impl Default for RuntimeMetrics {
    fn default() -> Self {
        Self {
            rtt_ms: 0.0,
            remote_buffer_ms: 0.0,
            packet_loss_pct: 0.0,
            bitrate_kbps: 0,
            connected: false,
            active_peer_id: None,
            active_peer_name: None,
            active_peer_ip: None,
            status_message: "就绪".to_string(),
            error_message: None,
            last_rx_packet: None,
            last_pong: None,
        }
    }
}

struct ActiveWorker {
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    _capture: Option<CaptureHandle>,
    _playback: Option<PlaybackHandle>,
}

impl ActiveWorker {
    fn stop(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        // Drop audio streams cleanly after worker thread exits
        drop(self._capture);
        drop(self._playback);
    }
}

pub struct NetVoiceEngine {
    config: RwLock<AppConfig>,
    discovery: Arc<DiscoveryService>,
    levels: Arc<SharedAudioLevels>,
    effective_gain_bits: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    jitter: Arc<Mutex<AdaptiveJitterBuffer>>,
    metrics: Arc<RwLock<RuntimeMetrics>>,
    worker: Mutex<Option<ActiveWorker>>,
    auto_connect_paused: AtomicBool,
    cached_inputs: RwLock<Vec<AudioDeviceInfo>>,
    cached_outputs: RwLock<Vec<AudioDeviceInfo>>,
}

impl NetVoiceEngine {
    pub fn new() -> Arc<Self> {
        let cfg = AppConfig::load();
        let params = cfg.latency_preset.params();
        let discovery = Arc::new(DiscoveryService::new(LocalIdentity {
            id: cfg.device_id.clone(),
            name: cfg.device_name.clone(),
            role: cfg.role,
            audio_port: cfg.audio_port,
            streaming: false,
        }));

        if let Some(ref manual_ip) = cfg.manual_peer_ip {
            if !manual_ip.trim().is_empty() {
                let _ = discovery.add_manual_peer(manual_ip.clone(), Some(cfg.audio_port));
            }
        }

        let initial_gain = cfg.volume * cfg.boost_mode.gain_multiplier();
        let engine = Arc::new(Self {
            effective_gain_bits: Arc::new(AtomicU32::new(initial_gain.to_bits())),
            muted: Arc::new(AtomicBool::new(cfg.muted)),
            jitter: Arc::new(Mutex::new(AdaptiveJitterBuffer::new(
                DEFAULT_SAMPLE_RATE,
                params.target_ms,
                params.max_ms,
            ))),
            metrics: Arc::new(RwLock::new(RuntimeMetrics::default())),
            worker: Mutex::new(None),
            auto_connect_paused: AtomicBool::new(false),
            cached_inputs: RwLock::new(list_input_devices()),
            cached_outputs: RwLock::new(list_output_devices()),
            config: RwLock::new(cfg),
            discovery,
            levels: Arc::new(SharedAudioLevels::new()),
        });

        engine.discovery.start();

        // Start receiver automatically if booted in Receiver role (e.g. Mac speaker mode!)
        if engine.config.read().role == Role::Receiver {
            let _ = engine.start_receiver();
        }

        engine
    }

    pub fn refresh_devices(&self) {
        *self.cached_inputs.write() = list_input_devices();
        *self.cached_outputs.write() = list_output_devices();
    }

    pub fn set_role(&self, role: Role) -> Result<(), String> {
        self.stop_active();
        {
            let mut cfg = self.config.write();
            cfg.role = role;
            let _ = cfg.save();
        }
        self.discovery.update_identity(|id| {
            id.role = role;
            id.streaming = false;
        });
        self.auto_connect_paused.store(false, Ordering::SeqCst);

        match role {
            Role::Receiver => {
                self.start_receiver()?;
            }
            Role::Sender => {
                let mut m = self.metrics.write();
                *m = RuntimeMetrics {
                    status_message: "请选择局域网中的输出端设备以开始发送声音".to_string(),
                    ..Default::default()
                };
            }
        }
        Ok(())
    }

    pub fn set_device_name(&self, name: String) -> Result<(), String> {
        let clean = name.trim().to_string();
        if clean.is_empty() {
            return Err("设备名称不能为空".to_string());
        }
        {
            let mut cfg = self.config.write();
            cfg.device_name = clean.clone();
            let _ = cfg.save();
        }
        self.discovery.update_identity(|id| id.name = clean);
        Ok(())
    }

    pub fn set_volume(&self, volume: f32) {
        let v = volume.clamp(0.0, 4.0);
        let boost_mul = {
            let mut cfg = self.config.write();
            cfg.volume = v;
            let _ = cfg.save();
            cfg.boost_mode.gain_multiplier()
        };
        let eff = v * boost_mul;
        self.effective_gain_bits
            .store(eff.to_bits(), Ordering::Relaxed);
    }

    pub fn set_boost_mode(&self, mode: BoostMode) {
        let eff = {
            let mut cfg = self.config.write();
            cfg.boost_mode = mode;
            let _ = cfg.save();
            cfg.volume * mode.gain_multiplier()
        };
        self.effective_gain_bits
            .store(eff.to_bits(), Ordering::Relaxed);
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
        let mut cfg = self.config.write();
        cfg.muted = muted;
        let _ = cfg.save();
    }

    pub fn set_auto_connect(&self, enabled: bool) {
        self.auto_connect_paused.store(false, Ordering::SeqCst);
        let mut cfg = self.config.write();
        cfg.auto_connect = enabled;
        let _ = cfg.save();
    }

    pub fn set_theme(&self, theme: String) {
        let mut cfg = self.config.write();
        cfg.theme = theme;
        let _ = cfg.save();
    }

    pub fn set_latency_preset(&self, preset: LatencyPreset) -> Result<(), String> {
        let params = preset.params();
        let was_streaming = self.worker.lock().is_some();
        let (role, active_peer) = {
            let mut cfg = self.config.write();
            cfg.latency_preset = preset;
            let _ = cfg.save();
            (cfg.role, self.metrics.read().active_peer_id.clone())
        };
        self.jitter.lock().reconfigure(params.target_ms, params.max_ms);

        // Restart active stream so new packet size / hardware buffer takes effect immediately
        if was_streaming {
            match role {
                Role::Receiver => self.start_receiver()?,
                Role::Sender => {
                    if let Some(pid) = active_peer {
                        self.connect_to_peer(&pid)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn set_input_device(&self, device_id: String) -> Result<(), String> {
        let was_streaming = self.worker.lock().is_some();
        let (role, active_peer) = {
            let mut cfg = self.config.write();
            cfg.input_device_id = device_id;
            let _ = cfg.save();
            (cfg.role, self.metrics.read().active_peer_id.clone())
        };
        if was_streaming && role == Role::Sender {
            if let Some(pid) = active_peer {
                self.connect_to_peer(&pid)?;
            }
        }
        Ok(())
    }

    pub fn set_output_device(&self, device_id: String) -> Result<(), String> {
        let was_streaming = self.worker.lock().is_some();
        let role = {
            let mut cfg = self.config.write();
            cfg.output_device_id = device_id;
            let _ = cfg.save();
            cfg.role
        };
        if was_streaming && role == Role::Receiver {
            self.start_receiver()?;
        }
        Ok(())
    }

    pub fn add_manual_peer(&self, ip: String) -> Result<PeerInfo, String> {
        let port = self.config.read().audio_port;
        let peer = self.discovery.add_manual_peer(ip.clone(), Some(port))?;
        {
            let mut cfg = self.config.write();
            cfg.manual_peer_ip = Some(peer.ip.clone());
            let _ = cfg.save();
        }
        Ok(peer)
    }

    pub fn remove_manual_peer(&self, peer_id: &str) {
        self.discovery.remove_manual_peer(peer_id);
        let mut cfg = self.config.write();
        cfg.manual_peer_ip = None;
        let _ = cfg.save();
    }

    pub fn stop_streaming_by_user(&self) {
        self.auto_connect_paused.store(true, Ordering::SeqCst);
        self.stop_active();
        let role = self.config.read().role;
        let mut m = self.metrics.write();
        *m = RuntimeMetrics {
            status_message: if role == Role::Sender {
                "已停止发送声音".to_string()
            } else {
                "已暂停接收扬声器播放".to_string()
            },
            ..Default::default()
        };
    }

    pub fn toggle_receiver(&self) -> Result<(), String> {
        if self.worker.lock().is_some() {
            self.stop_streaming_by_user();
            Ok(())
        } else {
            self.start_receiver()
        }
    }

    pub fn connect_to_peer(&self, peer_id: &str) -> Result<(), String> {
        let peer = self
            .discovery
            .find_peer(peer_id)
            .ok_or_else(|| "找不到该局域网设备，可能已离线".to_string())?;

        self.auto_connect_paused.store(false, Ordering::SeqCst);

        // Save preferred target peer & ensure sender role
        {
            let mut cfg = self.config.write();
            cfg.role = Role::Sender;
            cfg.target_peer_id = Some(peer.id.clone());
            let _ = cfg.save();
        }
        self.discovery.update_identity(|id| {
            id.role = Role::Sender;
        });

        self.start_sender(peer)
    }

    fn stop_active(&self) {
        if let Some(worker) = self.worker.lock().take() {
            worker.stop();
        }
        self.levels.update(0.0, 0.0, -96.0);
        self.jitter.lock().clear();
        self.discovery.update_identity(|id| id.streaming = false);
    }

    fn start_sender(&self, peer: PeerInfo) -> Result<(), String> {
        self.stop_active();

        let cfg = self.config.read().clone();
        let params = cfg.latency_preset.params();
        let dest_ip: Ipv4Addr = peer
            .ip
            .parse()
            .map_err(|_| format!("无效目标 IP: {}", peer.ip))?;
        let dest_addr = SocketAddr::V4(SocketAddrV4::new(dest_ip, peer.audio_port));

        let sock = create_audio_udp_socket(0)?;
        let (tx, rx) = bounded::<Vec<f32>>(32);

        let capture = match start_capture(
            &cfg.input_device_id,
            params.hw_buffer_frames,
            tx,
            self.levels.clone(),
        ) {
            Ok(c) => c,
            Err(e) => {
                let mut m = self.metrics.write();
                m.error_message = Some(e.clone());
                m.status_message = "音频采集启动失败".to_string();
                return Err(e);
            }
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();
        let effective_gain_bits = self.effective_gain_bits.clone();
        let muted = self.muted.clone();
        let metrics = self.metrics.clone();
        let levels = self.levels.clone();
        let sender_hash = hash_device_id(&cfg.device_id);
        let packet_frames = params.packet_frames;

        {
            let mut m = metrics.write();
            *m = RuntimeMetrics {
                connected: false,
                active_peer_id: Some(peer.id.clone()),
                active_peer_name: Some(peer.name.clone()),
                active_peer_ip: Some(peer.ip.clone()),
                status_message: format!("正在向 {} 发送低延迟声音", peer.name),
                error_message: None,
                ..Default::default()
            };
        }

        let join = thread::Builder::new()
            .name("netvoice-sender".into())
            .spawn(move || {
                let mut accum: Vec<f32> = Vec::with_capacity(packet_frames * 4);
                let mut pkt_buf = vec![0u8; HEADER_SIZE + packet_frames * 2 * 2 + 64];
                let mut rx_buf = [0u8; 256];
                let mut limiter = SoftLimiter::new(DEFAULT_SAMPLE_RATE);
                let mut seq: u32 = 1;
                let mut timestamp: u32 = 0;
                let mut ping_seq: u32 = 1;
                let mut last_ping = Instant::now() - Duration::from_secs(1);
                let mut bytes_sent_window: u64 = 0;
                let mut last_rate_tick = Instant::now();
                let mut last_audio_rx = Instant::now();

                while !stop_clone.load(Ordering::Relaxed) {
                    // 1. Drain any incoming Pong responses from receiver (non-blocking)
                    loop {
                        match sock.recv_from(&mut rx_buf) {
                            Ok((n, _)) => {
                                if let Some(h) = decode_header(&rx_buf[..n]) {
                                    if h.pkt_type == PACKET_PONG {
                                        if let Some(pong) = decode_pong(&rx_buf[..n]) {
                                            let now_ns = monotonic_ns();
                                            let rtt_ms = now_ns
                                                .saturating_sub(pong.echo_time_ns)
                                                as f32
                                                / 1_000_000.0;
                                            let mut m = metrics.write();
                                            m.rtt_ms = if m.rtt_ms == 0.0 {
                                                rtt_ms
                                            } else {
                                                m.rtt_ms * 0.7 + rtt_ms * 0.3
                                            };
                                            m.remote_buffer_ms = pong.buffer_ms;
                                            m.connected = pong.active;
                                            m.last_pong = Some(Instant::now());
                                            let sent = seq.max(1) as f32;
                                            m.packet_loss_pct =
                                                ((pong.lost_packets as f32 / sent) * 100.0)
                                                    .clamp(0.0, 100.0);
                                        }
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }

                    // 2. Send periodic ping every 400ms for live RTT + connection verification
                    if last_ping.elapsed() >= Duration::from_millis(400) {
                        let mut ping_buf = [0u8; 64];
                        let n = encode_ping(&mut ping_buf, sender_hash, ping_seq, monotonic_ns());
                        let _ = sock.send_to(&ping_buf[..n], dest_addr);
                        ping_seq = ping_seq.wrapping_add(1);
                        last_ping = Instant::now();

                        let mut m = metrics.write();
                        if let Some(lp) = m.last_pong {
                            if lp.elapsed() > Duration::from_secs(3) {
                                m.connected = false;
                            }
                        }
                    }

                    // 3. Receive captured stereo f32 frames (timeout 10ms so ping/stop stay responsive)
                    match rx.recv_timeout(Duration::from_millis(10)) {
                        Ok(mut chunk) => {
                            last_audio_rx = Instant::now();
                            let gain = if muted.load(Ordering::Relaxed) {
                                0.0
                            } else {
                                f32::from_bits(effective_gain_bits.load(Ordering::Relaxed))
                            };

                            for frame in chunk.chunks_exact_mut(2) {
                                let (l, r) = limiter.process_frame(frame[0], frame[1], gain);
                                frame[0] = l;
                                frame[1] = r;
                            }
                            let (ml, mr, peak_db) = compute_stereo_levels(&chunk);
                            levels.update(ml, mr, peak_db);
                            accum.extend_from_slice(&chunk);

                            let needed_samples = packet_frames * 2;
                            while accum.len() >= needed_samples {
                                let header = PacketHeader {
                                    pkt_type: PACKET_AUDIO,
                                    flags: FLAG_STEREO,
                                    channels: DEFAULT_CHANNELS,
                                    sample_bits: 16,
                                    seq,
                                    timestamp,
                                    sample_rate: DEFAULT_SAMPLE_RATE,
                                    sender_hash,
                                };
                                encode_header(&mut pkt_buf, &header);
                                let payload_bytes = encode_f32_to_i16_le(
                                    &accum[..needed_samples],
                                    &mut pkt_buf[HEADER_SIZE..],
                                );
                                let total_len = HEADER_SIZE + payload_bytes;
                                if let Ok(sent) = sock.send_to(&pkt_buf[..total_len], dest_addr) {
                                    bytes_sent_window += sent as u64;
                                }
                                accum.drain(..needed_samples);
                                seq = seq.wrapping_add(1);
                                timestamp = timestamp.wrapping_add(packet_frames as u32);
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            if last_audio_rx.elapsed() > Duration::from_millis(120) {
                                levels.decay();
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }

                    if last_rate_tick.elapsed() >= Duration::from_millis(500) {
                        let secs = last_rate_tick.elapsed().as_secs_f64().max(0.05);
                        let kbps = ((bytes_sent_window as f64 * 8.0) / secs / 1000.0) as u32;
                        metrics.write().bitrate_kbps = kbps;
                        bytes_sent_window = 0;
                        last_rate_tick = Instant::now();
                    }
                }

                // Inform receiver cleanly that stream ended
                let mut stop_pkt = [0u8; HEADER_SIZE];
                let n = encode_stop(&mut stop_pkt, sender_hash);
                let _ = sock.send_to(&stop_pkt[..n], dest_addr);
            })
            .map_err(|e| format!("启动发送线程失败: {}", e))?;

        *self.worker.lock() = Some(ActiveWorker {
            stop_flag,
            join: Some(join),
            _capture: Some(capture),
            _playback: None,
        });
        self.discovery.update_identity(|id| id.streaming = true);
        Ok(())
    }

    fn start_receiver(&self) -> Result<(), String> {
        self.stop_active();

        let cfg = self.config.read().clone();
        let params = cfg.latency_preset.params();
        self.jitter.lock().reconfigure(params.target_ms, params.max_ms);
        self.jitter.lock().clear();

        let sock = create_audio_udp_socket(cfg.audio_port)?;
        sock.set_read_timeout(Some(Duration::from_millis(25)))
            .map_err(|e| e.to_string())?;

        let playback = match start_playback(
            &cfg.output_device_id,
            params.hw_buffer_frames,
            self.jitter.clone(),
            self.effective_gain_bits.clone(),
            self.muted.clone(),
            self.levels.clone(),
        ) {
            Ok(p) => p,
            Err(e) => {
                let mut m = self.metrics.write();
                m.error_message = Some(e.clone());
                m.status_message = "扬声器输出启动失败".to_string();
                return Err(e);
            }
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();
        let jitter = self.jitter.clone();
        let metrics = self.metrics.clone();
        let discovery = self.discovery.clone();
        let self_hash = hash_device_id(&cfg.device_id);

        {
            let mut m = metrics.write();
            *m = RuntimeMetrics {
                connected: false,
                status_message: format!("扬声器就绪，等待局域网设备发送声音 (UDP :{})", cfg.audio_port),
                error_message: None,
                ..Default::default()
            };
        }

        let join = thread::Builder::new()
            .name("netvoice-receiver".into())
            .spawn(move || {
                let mut buf = vec![0u8; 4096];
                let mut pcm_f32 = Vec::<f32>::with_capacity(1024);
                let mut pong_buf = [0u8; 64];
                let mut bytes_rx_window: u64 = 0;
                let mut last_rate_tick = Instant::now();
                let active_sender_hash = AtomicU64::new(0);

                while !stop_clone.load(Ordering::Relaxed) {
                    match sock.recv_from(&mut buf) {
                        Ok((n, src)) => {
                            let Some(header) = decode_header(&buf[..n]) else {
                                continue;
                            };
                            let src_ip = src.ip().to_string();

                            match header.pkt_type {
                                PACKET_AUDIO => {
                                    bytes_rx_window += n as u64;
                                    decode_i16_le_to_f32(&buf[HEADER_SIZE..n], &mut pcm_f32);
                                    {
                                        let mut jb = jitter.lock();
                                        let prev = active_sender_hash.load(Ordering::Relaxed);
                                        if prev != header.sender_hash as u64 {
                                            jb.clear();
                                            active_sender_hash
                                                .store(header.sender_hash as u64, Ordering::Relaxed);
                                        }
                                        jb.push_packet(header.seq, &pcm_f32);
                                    }

                                    let mut m = metrics.write();
                                    m.last_rx_packet = Some(Instant::now());
                                    if !m.connected || m.active_peer_ip.as_deref() != Some(&src_ip) {
                                        let peer = discovery.find_peer_by_ip(&src_ip);
                                        let name = peer
                                            .as_ref()
                                            .map(|p| p.name.clone())
                                            .unwrap_or_else(|| src_ip.clone());
                                        m.active_peer_id = peer.map(|p| p.id);
                                        m.active_peer_name = Some(name.clone());
                                        m.active_peer_ip = Some(src_ip);
                                        m.connected = true;
                                        m.status_message = format!("正在播放来自 {} 的声音", name);
                                    }
                                }
                                PACKET_PING => {
                                    if let Some(send_ns) = decode_ping(&buf[..n]) {
                                        let (buf_ms, lost) = {
                                            let jb = jitter.lock();
                                            (jb.buffered_ms(), jb.lost_packets as u32)
                                        };
                                        let plen = encode_pong(
                                            &mut pong_buf,
                                            self_hash,
                                            header.seq,
                                            PongPayload {
                                                echo_time_ns: send_ns,
                                                buffer_ms: buf_ms,
                                                lost_packets: lost,
                                                active: true,
                                            },
                                        );
                                        let _ = sock.send_to(&pong_buf[..plen], src);
                                    }
                                }
                                PACKET_STOP => {
                                    jitter.lock().clear();
                                    let mut m = metrics.write();
                                    m.connected = false;
                                    m.active_peer_id = None;
                                    m.active_peer_name = None;
                                    m.active_peer_ip = None;
                                    m.bitrate_kbps = 0;
                                    m.status_message = "对方已停止发送，等待新连接…".to_string();
                                }
                                _ => {}
                            }
                        }
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.kind() == std::io::ErrorKind::TimedOut =>
                        {
                            let mut m = metrics.write();
                            if m.connected {
                                if let Some(last) = m.last_rx_packet {
                                    if last.elapsed() > Duration::from_secs(3) {
                                        m.connected = false;
                                        m.bitrate_kbps = 0;
                                        m.status_message =
                                            "扬声器就绪，等待局域网设备发送声音".to_string();
                                    }
                                }
                            }
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(10));
                        }
                    }

                    if last_rate_tick.elapsed() >= Duration::from_millis(500) {
                        let secs = last_rate_tick.elapsed().as_secs_f64().max(0.05);
                        let kbps = ((bytes_rx_window as f64 * 8.0) / secs / 1000.0) as u32;
                        let (buf_ms, loss_pct) = {
                            let jb = jitter.lock();
                            let total = (jb.received_packets + jb.lost_packets).max(1) as f32;
                            (jb.buffered_ms(), (jb.lost_packets as f32 / total) * 100.0)
                        };
                        let mut m = metrics.write();
                        m.bitrate_kbps = kbps;
                        m.remote_buffer_ms = buf_ms;
                        m.packet_loss_pct = loss_pct.clamp(0.0, 100.0);
                        bytes_rx_window = 0;
                        last_rate_tick = Instant::now();
                    }
                }
            })
            .map_err(|e| format!("启动接收线程失败: {}", e))?;

        *self.worker.lock() = Some(ActiveWorker {
            stop_flag,
            join: Some(join),
            _capture: None,
            _playback: Some(playback),
        });
        self.discovery.update_identity(|id| id.streaming = true);
        Ok(())
    }

    /// Periodically called by the 20Hz UI telemetry timer; also handles automatic peer reconnection.
    pub fn tick_and_snapshot(&self) -> TelemetrySnapshot {
        let peers = self.discovery.list_peers();
        let cfg = self.config.read().clone();

        // Auto-connect in Sender mode when enabled & not manually stopped
        if cfg.role == Role::Sender
            && cfg.auto_connect
            && !self.auto_connect_paused.load(Ordering::Relaxed)
            && self.worker.lock().is_none()
        {
            let candidate = cfg
                .target_peer_id
                .as_deref()
                .and_then(|tid| peers.iter().find(|p| p.id == tid && p.role == Role::Receiver))
                .or_else(|| peers.iter().find(|p| p.role == Role::Receiver));

            if let Some(target) = candidate {
                let _ = self.start_sender(target.clone());
            }
        }

        let streaming = self.worker.lock().is_some();
        let (level_l, level_r, peak_db) = if streaming {
            self.levels.read()
        } else {
            (0.0, 0.0, -96.0)
        };
        let m = self.metrics.read();

        let buffer_ms = match cfg.role {
            Role::Receiver => self.jitter.lock().buffered_ms(),
            Role::Sender => {
                if m.remote_buffer_ms > 0.1 {
                    m.remote_buffer_ms
                } else {
                    cfg.latency_preset.params().target_ms as f32
                }
            }
        };

        let hw_io_est_ms = (cfg.latency_preset.params().hw_buffer_frames as f32 * 1000.0)
            / DEFAULT_SAMPLE_RATE as f32
            + 4.5;
        let estimated_total_ms = if streaming && (m.connected || cfg.role == Role::Sender) {
            (m.rtt_ms * 0.5) + buffer_ms + hw_io_est_ms
        } else {
            0.0
        };

        TelemetrySnapshot {
            config: cfg,
            local_ip: primary_local_ip(),
            os: std::env::consts::OS.to_string(),
            peers,
            input_devices: self.cached_inputs.read().clone(),
            output_devices: self.cached_outputs.read().clone(),
            streaming,
            connected: m.connected,
            active_peer_id: m.active_peer_id.clone(),
            active_peer_name: m.active_peer_name.clone(),
            active_peer_ip: m.active_peer_ip.clone(),
            level_l,
            level_r,
            peak_db: (peak_db * 10.0).round() / 10.0,
            rtt_ms: (m.rtt_ms * 10.0).round() / 10.0,
            buffer_ms: (buffer_ms * 10.0).round() / 10.0,
            estimated_total_ms: (estimated_total_ms * 10.0).round() / 10.0,
            packet_loss_pct: (m.packet_loss_pct * 100.0).round() / 100.0,
            bitrate_kbps: m.bitrate_kbps,
            status_message: m.status_message.clone(),
            error_message: m.error_message.clone(),
        }
    }

    pub fn shutdown(&self) {
        self.stop_active();
        self.discovery.stop();
    }
}

fn create_audio_udp_socket(port: u16) -> Result<UdpSocket, String> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|e| format!("创建 UDP Socket 失败: {}", e))?;
    let _ = sock.set_reuse_address(true);
    // Hint OS/router for low-latency expedited forwarding (DSCP EF / IPTOS_LOWDELAY)
    #[cfg(not(windows))]
    {
        let _ = sock.set_tos(0xB8);
    }
    let _ = sock.set_recv_buffer_size(256 * 1024);
    let _ = sock.set_send_buffer_size(64 * 1024);
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port);
    sock.bind(&addr.into())
        .map_err(|e| format!("绑定音频端口 {} 失败: {}", port, e))?;
    if port == 0 {
        let _ = sock.set_nonblocking(true);
    }
    Ok(sock.into())
}

fn monotonic_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}
