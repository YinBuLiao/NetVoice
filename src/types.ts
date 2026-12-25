export type Role = "sender" | "receiver";

export type LatencyPreset = "ultra" | "gaming" | "balanced" | "stable";

export type BoostMode = "normal" | "boost" | "turbo";

export type ThemeMode = "system" | "light" | "dark";

export interface AppConfig {
  device_id: string;
  device_name: string;
  role: Role;
  audio_port: number;
  latency_preset: LatencyPreset;
  input_device_id: string;
  output_device_id: string;
  volume: number;
  boost_mode: BoostMode;
  muted: boolean;
  auto_connect: boolean;
  target_peer_id: string | null;
  manual_peer_ip: string | null;
  theme: ThemeMode;
}

export interface PeerInfo {
  id: string;
  name: string;
  ip: string;
  audio_port: number;
  os: string;
  role: Role;
  streaming: boolean;
  manual: boolean;
  last_seen_ms: number;
}

export interface AudioDeviceInfo {
  id: string;
  name: string;
  is_default: boolean;
  is_loopback: boolean;
}

export interface TelemetrySnapshot {
  config: AppConfig;
  local_ip: string;
  os: string;
  peers: PeerInfo[];
  input_devices: AudioDeviceInfo[];
  output_devices: AudioDeviceInfo[];
  streaming: boolean;
  connected: boolean;
  active_peer_id: string | null;
  active_peer_name: string | null;
  active_peer_ip: string | null;
  level_l: number;
  level_r: number;
  peak_db: number;
  rtt_ms: number;
  buffer_ms: number;
  estimated_total_ms: number;
  packet_loss_pct: number;
  bitrate_kbps: number;
  status_message: string;
  error_message: string | null;
}
