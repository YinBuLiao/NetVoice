import React, { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  AutoThemeIcon,
  BroadcastIcon,
  CheckIcon,
  CloseIcon,
  EditIcon,
  MacIcon,
  MoonIcon,
  PlusIcon,
  RefreshIcon,
  SpeakerIcon,
  SpeakerMuteIcon,
  SunIcon,
  WaveLogoIcon,
  WindowsIcon,
} from "./components/Icons";
import {
  BoostMode,
  LatencyPreset,
  PeerInfo,
  Role,
  TelemetrySnapshot,
  ThemeMode,
} from "./types";

const isTauriEnv = () =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

const MOCK_SNAPSHOT: TelemetrySnapshot = {
  config: {
    device_id: "preview-local",
    device_name: "MacBook Pro",
    role: "receiver",
    audio_port: 19821,
    latency_preset: "gaming",
    input_device_id: "system",
    output_device_id: "default",
    volume: 1.0,
    boost_mode: "boost",
    muted: false,
    auto_connect: true,
    target_peer_id: null,
    manual_peer_ip: null,
    theme: "system",
  },
  local_ip: "192.168.1.24",
  os: "macos",
  peers: [
    {
      id: "mock-win",
      name: "Gaming-PC",
      ip: "192.168.1.108",
      audio_port: 19821,
      os: "windows",
      role: "sender",
      streaming: false,
      manual: false,
      last_seen_ms: 200,
    },
  ],
  input_devices: [
    { id: "system", name: "系统声音（桌面/游戏内录）", is_default: true, is_loopback: true },
  ],
  output_devices: [
    { id: "default", name: "系统默认扬声器 / 耳机", is_default: true, is_loopback: false },
  ],
  streaming: true,
  connected: false,
  active_peer_id: null,
  active_peer_name: null,
  active_peer_ip: null,
  level_l: 0,
  level_r: 0,
  peak_db: -96,
  rtt_ms: 0,
  buffer_ms: 0,
  estimated_total_ms: 0,
  packet_loss_pct: 0,
  bitrate_kbps: 0,
  status_message: "扬声器就绪，等待局域网设备发送声音 (UDP :19821)",
  error_message: null,
};

const LATENCY_OPTIONS: { id: LatencyPreset; label: string; sub: string }[] = [
  { id: "ultra", label: "极速", sub: "6 ms" },
  { id: "gaming", label: "电竞", sub: "12 ms" },
  { id: "balanced", label: "均衡", sub: "20 ms" },
  { id: "stable", label: "稳定", sub: "40 ms" },
];

const BOOST_OPTIONS: { id: BoostMode; label: string; sub: string }[] = [
  { id: "normal", label: "原声", sub: "0 dB" },
  { id: "boost", label: "增强", sub: "+8 dB" },
  { id: "turbo", label: "强力", sub: "+16 dB" },
];

function osLabel(os: string): string {
  if (os === "macos" || os === "darwin") return "macOS";
  if (os === "windows") return "Windows";
  if (os === "linux") return "Linux";
  return "局域网";
}

function DeviceGlyph({ os, size = 18 }: { os: string; size?: number }) {
  if (os === "windows") return <WindowsIcon size={size} />;
  return <MacIcon size={size} />;
}

export const App: React.FC = () => {
  const [snap, setSnap] = useState<TelemetrySnapshot>(MOCK_SNAPSHOT);
  const [localError, setLocalError] = useState<string | null>(null);
  const [editingName, setEditingName] = useState(false);
  const [nameDraft, setNameDraft] = useState("");
  const [showManualIp, setShowManualIp] = useState(false);
  const [manualIpDraft, setManualIpDraft] = useState("");
  const [volumeDraft, setVolumeDraft] = useState<number | null>(null);
  const [systemDark, setSystemDark] = useState(() =>
    typeof window !== "undefined"
      ? window.matchMedia("(prefers-color-scheme: dark)").matches
      : false
  );
  const volumeCommitTimer = useRef<number | null>(null);

  // Track OS dark mode preference
  useEffect(() => {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = (e: MediaQueryListEvent) => setSystemDark(e.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  // Apply resolved theme to document root
  const resolvedTheme = useMemo(() => {
    const mode = snap.config.theme;
    if (mode === "light" || mode === "dark") return mode;
    return systemDark ? "dark" : "light";
  }, [snap.config.theme, systemDark]);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", resolvedTheme);
  }, [resolvedTheme]);

  // Connect to Tauri backend commands & 20Hz live telemetry stream
  useEffect(() => {
    if (!isTauriEnv()) return;

    let unlisten: (() => void) | null = null;
    invoke<TelemetrySnapshot>("get_snapshot")
      .then((initial) => setSnap(initial))
      .catch((err) => setLocalError(String(err)));

    listen<TelemetrySnapshot>("telemetry", (event) => {
      setSnap(event.payload);
    }).then((fn) => {
      unlisten = fn;
    });

    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  const role: Role = snap.config.role;
  const isSender = role === "sender";
  const displayVolume = volumeDraft !== null ? volumeDraft : snap.config.volume;
  const effectiveError = localError || snap.error_message;

  const callCommand = async <T,>(cmd: string, args?: Record<string, unknown>): Promise<T | null> => {
    setLocalError(null);
    if (!isTauriEnv()) return null;
    try {
      return await invoke<T>(cmd, args);
    } catch (err) {
      setLocalError(String(err));
      return null;
    }
  };

  const handleRoleSwitch = async (nextRole: Role) => {
    if (nextRole === role) return;
    const res = await callCommand<TelemetrySnapshot>("set_role", { role: nextRole });
    if (res) setSnap(res);
  };

  const handlePeerClick = async (peer: PeerInfo) => {
    if (!isSender) {
      // In receiver mode, clicking a peer lets the user switch to sender targeting it?
      // Better UX: show quick hint or do nothing accidentally unless in sender mode.
      return;
    }
    if (snap.streaming && snap.active_peer_id === peer.id) {
      const res = await callCommand<TelemetrySnapshot>("stop_streaming");
      if (res) setSnap(res);
    } else {
      const res = await callCommand<TelemetrySnapshot>("connect_peer", { peerId: peer.id });
      if (res) setSnap(res);
    }
  };

  const handlePrimaryAction = async () => {
    if (isSender) {
      if (snap.streaming) {
        const res = await callCommand<TelemetrySnapshot>("stop_streaming");
        if (res) setSnap(res);
      } else {
        const preferred =
          snap.peers.find((p) => p.id === snap.config.target_peer_id) ||
          snap.peers.find((p) => p.role === "receiver") ||
          snap.peers[0];
        if (!preferred) {
          setLocalError("未发现局域网接收端设备，请先在另一台电脑打开 NetVoice 并设为“输出端”，或点击左侧“+”手动输入 IP。");
          return;
        }
        const res = await callCommand<TelemetrySnapshot>("connect_peer", {
          peerId: preferred.id,
        });
        if (res) setSnap(res);
      }
    } else {
      const res = await callCommand<TelemetrySnapshot>("toggle_receiver");
      if (res) setSnap(res);
    }
  };

  const handleVolumeInput = (val: number) => {
    setVolumeDraft(val);
    if (volumeCommitTimer.current) {
      window.clearTimeout(volumeCommitTimer.current);
    }
    if (isTauriEnv()) {
      invoke("set_volume", { volume: val }).catch(() => {});
    }
    volumeCommitTimer.current = window.setTimeout(() => {
      setVolumeDraft(null);
    }, 250);
  };

  const handleMuteToggle = async () => {
    const res = await callCommand<TelemetrySnapshot>("set_muted", {
      muted: !snap.config.muted,
    });
    if (res) setSnap(res);
  };

  const handleBoostChange = async (mode: BoostMode) => {
    const res = await callCommand<TelemetrySnapshot>("set_boost_mode", { mode });
    if (res) setSnap(res);
  };

  const handlePresetChange = async (preset: LatencyPreset) => {
    const res = await callCommand<TelemetrySnapshot>("set_latency_preset", { preset });
    if (res) setSnap(res);
  };

  const handleDeviceChange = async (deviceId: string) => {
    if (isSender) {
      const res = await callCommand<TelemetrySnapshot>("set_input_device", { deviceId });
      if (res) setSnap(res);
    } else {
      const res = await callCommand<TelemetrySnapshot>("set_output_device", { deviceId });
      if (res) setSnap(res);
    }
  };

  const handleRefreshDevices = async () => {
    const res = await callCommand<TelemetrySnapshot>("refresh_devices");
    if (res) setSnap(res);
  };

  const handleAutoConnectToggle = async () => {
    const res = await callCommand<TelemetrySnapshot>("set_auto_connect", {
      enabled: !snap.config.auto_connect,
    });
    if (res) setSnap(res);
  };

  const handleSaveName = async () => {
    const clean = nameDraft.trim();
    setEditingName(false);
    if (!clean || clean === snap.config.device_name) return;
    const res = await callCommand<TelemetrySnapshot>("set_device_name", { name: clean });
    if (res) setSnap(res);
  };

  const handleAddManualPeer = async () => {
    const ip = manualIpDraft.trim();
    if (!ip) return;
    const peer = await callCommand<PeerInfo>("add_manual_peer", { ip });
    if (peer) {
      setManualIpDraft("");
      setShowManualIp(false);
      if (isSender) {
        const res = await callCommand<TelemetrySnapshot>("connect_peer", { peerId: peer.id });
        if (res) setSnap(res);
      }
    }
  };

  const cycleTheme = async () => {
    const order: ThemeMode[] = ["system", "light", "dark"];
    const next = order[(order.indexOf(snap.config.theme) + 1) % order.length];
    const res = await callCommand<TelemetrySnapshot>("set_theme", { theme: next });
    if (res) {
      setSnap(res);
    } else {
      setSnap((prev) => ({ ...prev, config: { ...prev.config, theme: next } }));
    }
  };

  // Compute live animated wave heights driven by actual audio levels
  const avgLevel = Math.max(snap.level_l, snap.level_r);
  const waveHeights = useMemo(() => {
    const factors = [0.45, 0.85, 1.0, 0.72, 0.92, 0.55];
    return factors.map((f, idx) => {
      if (!snap.streaming) return 4;
      const pulse = avgLevel > 0.02 ? avgLevel * f * 18 + 4 : 4 + ((idx % 2) * 2);
      return Math.min(22, Math.max(4, Math.round(pulse)));
    });
  }, [snap.streaming, avgLevel]);

  // Sort peers: receivers first when in sender mode
  const sortedPeers = useMemo(() => {
    return [...snap.peers].sort((a, b) => {
      if (isSender) {
        if (a.role === "receiver" && b.role !== "receiver") return -1;
        if (a.role !== "receiver" && b.role === "receiver") return 1;
      }
      return a.name.localeCompare(b.name);
    });
  }, [snap.peers, isSender]);

  const sliderPct = Math.min(100, Math.round((displayVolume / 4.0) * 100));
  const sliderBg = `linear-gradient(90deg, var(--accent) 0%, var(--accent) ${sliderPct}%, var(--meter-track) ${sliderPct}%, var(--meter-track) 100%)`;
  const isWeakSignal =
    snap.streaming &&
    !snap.config.muted &&
    snap.peak_db > -62 &&
    snap.peak_db < -26 &&
    snap.config.boost_mode !== "turbo";

  const remoteNodeTitle = snap.active_peer_name
    ? snap.active_peer_name
    : isSender
    ? "未选择输出端"
    : "等待局域网输入";

  const remoteNodeSub = snap.active_peer_ip
    ? snap.active_peer_ip
    : isSender
    ? "从左侧列表选择设备"
    : `UDP 端口 ${snap.config.audio_port}`;

  return (
    <div className="app-shell">
      {/* ==================== Left Apple Sidebar ==================== */}
      <aside className="sidebar">
        <div className="sidebar-drag-bar" data-tauri-drag-region />

        <div className="sidebar-header">
          <div className="brand-row">
            <div className="brand-icon">
              <WaveLogoIcon size={19} />
            </div>
            <div className="brand-meta">
              <div className="brand-title-line">
                <span className="brand-title">NetVoice</span>
              </div>
              {editingName ? (
                <div className="name-edit-row">
                  <input
                    className="apple-input"
                    value={nameDraft}
                    autoFocus
                    onChange={(e) => setNameDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") handleSaveName();
                      if (e.key === "Escape") setEditingName(false);
                    }}
                    onBlur={handleSaveName}
                  />
                </div>
              ) : (
                <button
                  className="local-device-btn"
                  title="点击修改本机显示名称"
                  onClick={() => {
                    setNameDraft(snap.config.device_name);
                    setEditingName(true);
                  }}
                >
                  <span>{snap.config.device_name}</span>
                  <EditIcon size={11} />
                </button>
              )}
            </div>
          </div>

          {/* Apple Segmented Role Switcher */}
          <div className="segmented" role="tablist" aria-label="设备模式切换">
            <div className={`segmented-thumb ${!isSender ? "right" : ""}`} />
            <button
              className={`segmented-btn ${isSender ? "active" : ""}`}
              onClick={() => handleRoleSwitch("sender")}
            >
              <BroadcastIcon size={14} />
              <span>输入端</span>
            </button>
            <button
              className={`segmented-btn ${!isSender ? "active" : ""}`}
              onClick={() => handleRoleSwitch("receiver")}
            >
              <SpeakerIcon size={14} />
              <span>输出端</span>
            </button>
          </div>
        </div>

        {/* Discovered LAN Devices */}
        <div className="peers-section">
          <div className="section-heading">
            <div className="section-label">
              <span className="radar-dot" />
              <span>局域网设备 ({sortedPeers.length})</span>
            </div>
            <button
              className="icon-btn"
              title="手动添加局域网 IP"
              onClick={() => setShowManualIp((v) => !v)}
            >
              {showManualIp ? <CloseIcon size={13} /> : <PlusIcon size={14} />}
            </button>
          </div>

          {showManualIp && (
            <div className="manual-ip-box">
              <input
                className="apple-input"
                placeholder="输入对方 IP，例如 192.168.1.50"
                value={manualIpDraft}
                autoFocus
                onChange={(e) => setManualIpDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") handleAddManualPeer();
                  if (e.key === "Escape") setShowManualIp(false);
                }}
              />
              <div className="manual-ip-actions">
                <button
                  className="apple-btn subtle"
                  onClick={() => setShowManualIp(false)}
                >
                  取消
                </button>
                <button
                  className="apple-btn primary"
                  style={{ height: 28, padding: "0 12px", fontSize: 12 }}
                  onClick={handleAddManualPeer}
                >
                  添加并连接
                </button>
              </div>
            </div>
          )}

          <div className="peers-list">
            {sortedPeers.length === 0 ? (
              <div className="empty-peers">
                <strong>正在自动搜索局域网…</strong>
                在另一台 Windows 或 Mac 上启动 NetVoice，设备将自动出现在这里。
              </div>
            ) : (
              sortedPeers.map((peer) => {
                const isActive = snap.active_peer_id === peer.id && snap.streaming;
                return (
                  <button
                    key={peer.id}
                    className={`peer-item ${isActive ? "selected" : ""}`}
                    onClick={() => handlePeerClick(peer)}
                    title={
                      isSender
                        ? isActive
                          ? "点击停止向此设备发送声音"
                          : "点击向此设备发送本机声音"
                        : "当前为输出端（接收播放模式）"
                    }
                  >
                    <div className="peer-avatar">
                      <DeviceGlyph os={peer.os} size={17} />
                    </div>
                    <div className="peer-info">
                      <div className="peer-name-row">
                        <span className="peer-name">{peer.name}</span>
                        <span className={`role-chip ${peer.role}`}>
                          {peer.role === "receiver" ? "输出端" : "输入端"}
                        </span>
                      </div>
                      <div className="peer-sub">
                        <span>{peer.ip}</span>
                        <span>·</span>
                        <span>{osLabel(peer.os)}</span>
                      </div>
                    </div>
                    {isActive && (
                      <div className="peer-status-badge">
                        <CheckIcon size={15} />
                      </div>
                    )}
                  </button>
                );
              })
            )}
          </div>
        </div>

        {/* Sidebar Footer */}
        <div className="sidebar-footer">
          {isSender && (
            <div className="toggle-row">
              <span>自动连接上次设备</span>
              <button
                className={`apple-switch ${snap.config.auto_connect ? "on" : ""}`}
                role="switch"
                aria-checked={snap.config.auto_connect}
                onClick={handleAutoConnectToggle}
              />
            </div>
          )}
          <div className="ip-pill-row">
            <span>本机局域网 IP</span>
            <span>
              {snap.local_ip}:{snap.config.audio_port}
            </span>
          </div>
        </div>
      </aside>

      {/* ==================== Right Detail Workspace ==================== */}
      <main className="main-stage">
        <header className="main-topbar" data-tauri-drag-region>
          <span className="topbar-title" data-tauri-drag-region>
            {isSender
              ? "输入端模式 · 发送本机系统声音至局域网"
              : "输出端模式 · 通过本机扬声器低延迟播放"}
          </span>
          <button className="theme-pill" onClick={cycleTheme} title="切换外观主题">
            {snap.config.theme === "light" ? (
              <>
                <SunIcon size={13} />
                <span>浅色</span>
              </>
            ) : snap.config.theme === "dark" ? (
              <>
                <MoonIcon size={13} />
                <span>深色</span>
              </>
            ) : (
              <>
                <AutoThemeIcon size={13} />
                <span>自动</span>
              </>
            )}
          </button>
        </header>

        <div className="main-content">
          {/* Hero Audio Routing Card */}
          <section className="apple-card hero-card">
            <div className="hero-top">
              <div
                className={`status-badge ${
                  snap.connected ? "live" : snap.streaming ? "active" : ""
                }`}
              >
                <span className="status-dot" />
                <span>
                  {snap.connected
                    ? isSender
                      ? "已建立低延迟音频传输"
                      : "正在实时播放局域网声音"
                    : snap.streaming
                    ? isSender
                      ? "正在发送音频流"
                      : "扬声器监听中 · 等待发声"
                    : "待机"}
                </span>
              </div>
              <span style={{ fontSize: 11.5, color: "var(--text-tertiary)", fontVariantNumeric: "tabular-nums" }}>
                48 kHz · 16-bit 无损 PCM · UDP
              </span>
            </div>

            {/* AirPlay-style Visual Audio Route */}
            <div className="routing-diagram">
              {/* Source Node (left) */}
              <div className="route-node">
                <div className={`node-icon ${isSender ? "accent" : ""}`}>
                  {isSender ? (
                    <DeviceGlyph os={snap.os} size={20} />
                  ) : (
                    <BroadcastIcon size={19} />
                  )}
                </div>
                <div className="node-text">
                  <div className="node-title">
                    {isSender ? snap.config.device_name : remoteNodeTitle}
                  </div>
                  <div className="node-sub">
                    {isSender ? "输入端（本机声音）" : remoteNodeSub}
                  </div>
                </div>
              </div>

              {/* Bridge */}
              <div className="route-bridge">
                <div className={`wave-bars ${snap.streaming ? "live" : ""}`}>
                  {waveHeights.map((h, i) => (
                    <span key={i} className="wave-bar" style={{ height: `${h}px` }} />
                  ))}
                </div>
                <span
                  className={`latency-pill ${
                    snap.estimated_total_ms > 0 && snap.estimated_total_ms <= 30
                      ? "good"
                      : ""
                  }`}
                >
                  {snap.estimated_total_ms > 0
                    ? `约 ${snap.estimated_total_ms.toFixed(1)} ms`
                    : "低延迟直连"}
                </span>
              </div>

              {/* Destination Node (right) */}
              <div className="route-node right">
                <div className="node-text">
                  <div className="node-title">
                    {isSender ? remoteNodeTitle : snap.config.device_name}
                  </div>
                  <div className="node-sub">
                    {isSender ? remoteNodeSub : "输出端（本机扬声器）"}
                  </div>
                </div>
                <div className={`node-icon ${!isSender ? "green" : ""}`}>
                  {!isSender ? (
                    <SpeakerIcon size={20} />
                  ) : (
                    <SpeakerIcon size={19} />
                  )}
                </div>
              </div>
            </div>

            {effectiveError && <div className="error-banner">{effectiveError}</div>}

            <div className="hero-actions">
              <span className="status-caption" title={snap.status_message}>
                {snap.status_message}
              </span>
              <button
                className={`apple-btn ${snap.streaming ? "danger" : "primary"}`}
                onClick={handlePrimaryAction}
              >
                {isSender ? (
                  snap.streaming ? (
                    <>停止发送</>
                  ) : (
                    <>
                      <BroadcastIcon size={15} />
                      开始发送声音
                    </>
                  )
                ) : snap.streaming ? (
                  <>暂停接收播放</>
                ) : (
                  <>
                    <SpeakerIcon size={15} />
                    开启扬声器接收
                  </>
                )}
              </button>
            </div>
          </section>

          {/* Live Stereo Meter & Volume Control Card */}
          <section className="apple-card audio-card">
            <div className="meter-stack">
              <div className="meter-row">
                <span className="meter-ch">L</span>
                <div className="meter-track">
                  <div
                    className="meter-fill"
                    style={{ width: `${Math.round(snap.level_l * 100)}%` }}
                  />
                </div>
              </div>
              <div className="meter-row">
                <span className="meter-ch">R</span>
                <div className="meter-track">
                  <div
                    className="meter-fill"
                    style={{ width: `${Math.round(snap.level_r * 100)}%` }}
                  />
                </div>
              </div>
            </div>

            <div className="volume-row">
              <button
                className={`mute-btn ${snap.config.muted ? "muted" : ""}`}
                onClick={handleMuteToggle}
                title={snap.config.muted ? "取消静音" : "静音"}
              >
                {snap.config.muted ? (
                  <SpeakerMuteIcon size={16} />
                ) : (
                  <SpeakerIcon size={16} />
                )}
              </button>
              <input
                className="apple-slider"
                type="range"
                min={0}
                max={4.0}
                step={0.05}
                value={displayVolume}
                style={{ background: sliderBg }}
                onChange={(e) => handleVolumeInput(parseFloat(e.target.value))}
              />
              <span className="volume-val">
                {snap.config.muted ? "静音" : `${Math.round(displayVolume * 100)}%`}
              </span>
            </div>

            <div className="boost-row">
              <div className="setting-label-col">
                <span className="setting-title">响度增强</span>
                <span className="setting-desc">内置动态防破音限幅，解决 Windows 低音量内录声音小</span>
              </div>
              <div className="boost-group">
                {BOOST_OPTIONS.map((opt) => (
                  <button
                    key={opt.id}
                    className={`preset-btn ${
                      (snap.config.boost_mode || "boost") === opt.id ? "active" : ""
                    }`}
                    onClick={() => handleBoostChange(opt.id)}
                  >
                    <strong>{opt.label}</strong>
                    <span>{opt.sub}</span>
                  </button>
                ))}
              </div>
            </div>

            {isWeakSignal && (
              <div className="hint-banner">
                检测到当前音频电平偏弱（{snap.peak_db.toFixed(0)} dBFS）。若 Windows 任务栏音量调得很低，可切换为「强力 +16 dB」或调高 Windows 端音量。
              </div>
            )}
          </section>

          {/* Apple System Settings Grouped Card */}
          <section className="apple-card settings-card">
            {/* Row 1: Audio Source / Speaker */}
            <div className="setting-row">
              <div className="setting-label-col">
                <span className="setting-title">
                  {isSender ? "音频采集来源" : "扬声器输出设备"}
                </span>
                <span className="setting-desc">
                  {isSender
                    ? "默认直接内录系统与游戏声音"
                    : "选择播放局域网声音的扬声器或耳机"}
                </span>
              </div>
              <div className="device-select-wrap">
                <select
                  className="apple-select"
                  value={
                    isSender
                      ? snap.config.input_device_id
                      : snap.config.output_device_id
                  }
                  onChange={(e) => handleDeviceChange(e.target.value)}
                >
                  {(isSender ? snap.input_devices : snap.output_devices).map((dev) => (
                    <option key={dev.id} value={dev.id}>
                      {dev.name}
                    </option>
                  ))}
                </select>
                <button
                  className="icon-btn"
                  title="刷新音频设备列表"
                  onClick={handleRefreshDevices}
                >
                  <RefreshIcon size={14} />
                </button>
              </div>
            </div>

            <div className="setting-divider" />

            {/* Row 2: Latency Preset */}
            <div className="setting-row">
              <div className="setting-label-col">
                <span className="setting-title">延迟与缓冲模式</span>
                <span className="setting-desc">
                  有线推荐“极速/电竞”，Wi-Fi 波动可选“均衡”
                </span>
              </div>
              <div className="preset-group">
                {LATENCY_OPTIONS.map((opt) => (
                  <button
                    key={opt.id}
                    className={`preset-btn ${
                      snap.config.latency_preset === opt.id ? "active" : ""
                    }`}
                    onClick={() => handlePresetChange(opt.id)}
                  >
                    <strong>{opt.label}</strong>
                    <span>{opt.sub}</span>
                  </button>
                ))}
              </div>
            </div>

            {/* Row 3: Live Telemetry Strip */}
            <div className="telemetry-grid">
              <div className="telemetry-cell">
                <span className="telemetry-label">网络往返 RTT</span>
                <span className={`telemetry-value ${snap.rtt_ms > 0 && snap.rtt_ms < 8 ? "good" : ""}`}>
                  {snap.rtt_ms > 0 ? `${snap.rtt_ms.toFixed(1)} ms` : "--"}
                </span>
                <span className="telemetry-sub">局域网直连</span>
              </div>
              <div className="telemetry-cell">
                <span className="telemetry-label">抖动缓冲</span>
                <span className="telemetry-value">
                  {snap.streaming ? `${snap.buffer_ms.toFixed(1)} ms` : "--"}
                </span>
                <span className="telemetry-sub">自动时钟同步</span>
              </div>
              <div className="telemetry-cell">
                <span className="telemetry-label">预估总延迟</span>
                <span
                  className={`telemetry-value ${
                    snap.estimated_total_ms > 0 && snap.estimated_total_ms <= 28
                      ? "good"
                      : ""
                  }`}
                >
                  {snap.estimated_total_ms > 0
                    ? `${snap.estimated_total_ms.toFixed(1)} ms`
                    : "--"}
                </span>
                <span className="telemetry-sub">采集 + 网络 + 播放</span>
              </div>
              <div className="telemetry-cell">
                <span className="telemetry-label">实时码率 / 丢包</span>
                <span className="telemetry-value">
                  {snap.bitrate_kbps > 0
                    ? `${(snap.bitrate_kbps / 1000).toFixed(2)} Mbps`
                    : "--"}
                </span>
                <span className="telemetry-sub">
                  丢包 {snap.packet_loss_pct.toFixed(2)}%
                </span>
              </div>
            </div>
          </section>
        </div>
      </main>
    </div>
  );
};
