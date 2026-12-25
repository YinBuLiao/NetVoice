use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Sender,
    Receiver,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LatencyPreset {
    Ultra,    // 6ms target, 2.5ms packet (120 frames)
    Gaming,   // 12ms target, 2.5ms packet (120 frames)
    Balanced, // 20ms target, 5ms packet (240 frames)
    Stable,   // 40ms target, 5ms packet (240 frames)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoostMode {
    Normal, // 0 dB  (1.0x)
    Boost,  // +8 dB (2.5x)
    Turbo,  // +16 dB (6.3x)
}

impl Default for BoostMode {
    fn default() -> Self {
        BoostMode::Boost
    }
}

impl BoostMode {
    pub fn gain_multiplier(self) -> f32 {
        match self {
            BoostMode::Normal => 1.0,
            BoostMode::Boost => 2.51, // +8 dB
            BoostMode::Turbo => 6.31, // +16 dB
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LatencyParams {
    pub target_ms: u32,
    pub packet_frames: usize,
    pub max_ms: u32,
    pub hw_buffer_frames: u32,
}

impl LatencyPreset {
    pub fn params(self) -> LatencyParams {
        match self {
            LatencyPreset::Ultra => LatencyParams {
                target_ms: 6,
                packet_frames: 120,
                max_ms: 28,
                hw_buffer_frames: 128,
            },
            LatencyPreset::Gaming => LatencyParams {
                target_ms: 12,
                packet_frames: 120,
                max_ms: 44,
                hw_buffer_frames: 128,
            },
            LatencyPreset::Balanced => LatencyParams {
                target_ms: 20,
                packet_frames: 240,
                max_ms: 72,
                hw_buffer_frames: 256,
            },
            LatencyPreset::Stable => LatencyParams {
                target_ms: 40,
                packet_frames: 240,
                max_ms: 120,
                hw_buffer_frames: 256,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub role: Role,
    pub audio_port: u16,
    pub latency_preset: LatencyPreset,
    pub input_device_id: String,
    pub output_device_id: String,
    pub volume: f32,
    #[serde(default)]
    pub boost_mode: BoostMode,
    pub muted: bool,
    pub auto_connect: bool,
    pub target_peer_id: Option<String>,
    pub manual_peer_ip: Option<String>,
    pub theme: String, // "system" | "light" | "dark"
}

fn generate_device_id() -> String {
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn default_device_name() -> String {
    let raw = hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_default();
    let trimmed = raw.trim().trim_end_matches(".local").trim();
    if trimmed.is_empty() {
        if cfg!(target_os = "macos") {
            "Mac".to_string()
        } else if cfg!(target_os = "windows") {
            "Windows PC".to_string()
        } else {
            "Desktop".to_string()
        }
    } else {
        trimmed.to_string()
    }
}

fn default_role() -> Role {
    if cfg!(target_os = "windows") {
        Role::Sender
    } else {
        Role::Receiver
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        let role = default_role();
        Self {
            device_id: generate_device_id(),
            device_name: default_device_name(),
            role,
            audio_port: crate::network::protocol::DEFAULT_AUDIO_PORT,
            latency_preset: LatencyPreset::Gaming,
            input_device_id: "system".to_string(),
            output_device_id: "default".to_string(),
            volume: 1.0,
            // Default to Boost (+8 dB) on Receiver so Mac speakers sound loud and full immediately
            boost_mode: if role == Role::Receiver {
                BoostMode::Boost
            } else {
                BoostMode::Normal
            },
            muted: false,
            auto_connect: true,
            target_peer_id: None,
            manual_peer_ip: None,
            theme: "system".to_string(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("NetVoice").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&content) {
                if cfg.device_id.is_empty() {
                    cfg.device_id = generate_device_id();
                }
                if cfg.device_name.trim().is_empty() {
                    cfg.device_name = default_device_name();
                }
                if cfg.audio_port == 0 {
                    cfg.audio_port = crate::network::protocol::DEFAULT_AUDIO_PORT;
                }
                if cfg.input_device_id.is_empty() {
                    cfg.input_device_id = "system".to_string();
                }
                if cfg.output_device_id.is_empty() {
                    cfg.output_device_id = "default".to_string();
                }
                cfg.volume = cfg.volume.clamp(0.0, 4.0);
                return cfg;
            }
        }
        let cfg = Self::default();
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let data = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, data).map_err(|e| e.to_string())
    }
}
