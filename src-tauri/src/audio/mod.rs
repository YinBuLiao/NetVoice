pub mod dsp;
pub mod jitter;

use crate::audio::dsp::{compute_stereo_levels, StereoResampler};
use crate::audio::jitter::AdaptiveJitterBuffer;
use crate::network::protocol::DEFAULT_SAMPLE_RATE;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, SampleFormat, SampleRate, Stream, StreamConfig};
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub is_loopback: bool,
}

pub struct SharedAudioLevels {
    pub left: AtomicU32,    // f32 bits
    pub right: AtomicU32,   // f32 bits
    pub peak_db: AtomicU32, // f32 bits (-96.0 .. 0.0)
}

impl SharedAudioLevels {
    pub fn new() -> Self {
        Self {
            left: AtomicU32::new(0),
            right: AtomicU32::new(0),
            peak_db: AtomicU32::new((-96.0f32).to_bits()),
        }
    }

    pub fn update(&self, l: f32, r: f32, peak_db: f32) {
        self.left.store(l.to_bits(), Ordering::Relaxed);
        self.right.store(r.to_bits(), Ordering::Relaxed);
        self.peak_db.store(peak_db.to_bits(), Ordering::Relaxed);
    }

    pub fn decay(&self) {
        let l = f32::from_bits(self.left.load(Ordering::Relaxed)) * 0.78;
        let r = f32::from_bits(self.right.load(Ordering::Relaxed)) * 0.78;
        let db = f32::from_bits(self.peak_db.load(Ordering::Relaxed));
        self.update(
            if l < 0.005 { 0.0 } else { l },
            if r < 0.005 { 0.0 } else { r },
            if l < 0.005 && r < 0.005 { -96.0 } else { db },
        );
    }

    pub fn read(&self) -> (f32, f32, f32) {
        (
            f32::from_bits(self.left.load(Ordering::Relaxed)),
            f32::from_bits(self.right.load(Ordering::Relaxed)),
            f32::from_bits(self.peak_db.load(Ordering::Relaxed)),
        )
    }
}

pub fn list_output_devices() -> Vec<AudioDeviceInfo> {
    let mut list = vec![AudioDeviceInfo {
        id: "default".to_string(),
        name: "系统默认扬声器 / 耳机".to_string(),
        is_default: true,
        is_loopback: false,
    }];
    let host = cpal::default_host();
    let default_name = host
        .default_output_device()
        .and_then(|d| d.name().ok())
        .unwrap_or_default();

    if let Ok(devices) = host.output_devices() {
        for dev in devices {
            if let Ok(name) = dev.name() {
                let is_def = !default_name.is_empty() && name == default_name;
                list.push(AudioDeviceInfo {
                    id: format!("out:{}", name),
                    name,
                    is_default: is_def,
                    is_loopback: false,
                });
            }
        }
    }
    list
}

pub fn list_input_devices() -> Vec<AudioDeviceInfo> {
    let mut list = vec![AudioDeviceInfo {
        id: "system".to_string(),
        name: if cfg!(target_os = "windows") {
            "系统声音（WASAPI 游戏/桌面内录）".to_string()
        } else {
            "系统声音（macOS 原生桌面内录）".to_string()
        },
        is_default: true,
        is_loopback: true,
    }];

    let host = cpal::default_host();

    // On Windows, any output device can be captured directly via WASAPI loopback!
    #[cfg(target_os = "windows")]
    if let Ok(outputs) = host.output_devices() {
        for dev in outputs {
            if let Ok(name) = dev.name() {
                list.push(AudioDeviceInfo {
                    id: format!("loopback:{}", name),
                    name: format!("内录: {}", name),
                    is_default: false,
                    is_loopback: true,
                });
            }
        }
    }

    if let Ok(inputs) = host.input_devices() {
        for dev in inputs {
            if let Ok(name) = dev.name() {
                list.push(AudioDeviceInfo {
                    id: format!("in:{}", name),
                    name,
                    is_default: false,
                    is_loopback: false,
                });
            }
        }
    }
    list
}

/// Handle to an active capture stream (either cpal or macOS native CoreAudio Process Tap).
pub struct CaptureHandle {
    _cpal_stream: Option<Stream>,
    #[cfg(target_os = "macos")]
    _macos_tap: Option<MacosTapGuard>,
}

// Safety: CaptureHandle is only dropped on shutdown/restart from the engine coordinator thread.
unsafe impl Send for CaptureHandle {}

pub fn start_capture(
    device_id: &str,
    hw_buffer_frames: u32,
    tx: Sender<Vec<f32>>,
    levels: Arc<SharedAudioLevels>,
) -> Result<CaptureHandle, String> {
    #[cfg(target_os = "macos")]
    if device_id == "system" {
        return start_macos_system_tap(tx, levels);
    }

    let _ = levels;
    let host = cpal::default_host();
    let device: Device = if device_id == "system" {
        // On Windows, building an input stream on the default OUTPUT device enables WASAPI Loopback!
        #[cfg(target_os = "windows")]
        {
            host.default_output_device()
                .ok_or_else(|| "未找到 Windows 默认音频输出设备，无法开启系统内录".to_string())?
        }
        #[cfg(not(target_os = "windows"))]
        {
            host.default_input_device()
                .ok_or_else(|| "未找到默认音频输入设备".to_string())?
        }
    } else if let Some(name) = device_id.strip_prefix("loopback:") {
        host.output_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.name().ok().as_deref() == Some(name))
            .ok_or_else(|| format!("未找到内录设备: {}", name))?
    } else if let Some(name) = device_id.strip_prefix("in:") {
        host.input_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.name().ok().as_deref() == Some(name))
            .ok_or_else(|| format!("未找到输入设备: {}", name))?
    } else {
        host.default_input_device()
            .ok_or_else(|| "未找到默认音频输入设备".to_string())?
    };

    // For WASAPI loopback on Windows, default_output_config() returns the device's exact mix format
    let supported = if device_id == "system" || device_id.starts_with("loopback:") {
        device
            .default_output_config()
            .or_else(|_| device.default_input_config())
            .map_err(|e| format!("无法获取音频采集配置: {}", e))?
    } else {
        device
            .default_input_config()
            .map_err(|e| format!("无法获取输入设备配置: {}", e))?
    };

    let sample_format = supported.sample_format();
    let src_channels = supported.channels() as usize;
    let src_rate = supported.sample_rate().0;

    let mut cfg: StreamConfig = supported.into();
    // Request low-latency fixed buffer size where possible (skip forcing on Windows WASAPI loopback which prefers default)
    #[cfg(not(target_os = "windows"))]
    {
        cfg.buffer_size = BufferSize::Fixed(hw_buffer_frames);
    }
    #[cfg(target_os = "windows")]
    {
        let _ = hw_buffer_frames;
        cfg.buffer_size = BufferSize::Default;
    }

    let build_with = |stream_cfg: &StreamConfig| -> Result<Stream, cpal::BuildStreamError> {
        let mut resampler = StereoResampler::new(src_rate, DEFAULT_SAMPLE_RATE);
        let err_fn = |err| eprintln!("[audio capture] stream error: {}", err);

        match sample_format {
            SampleFormat::F32 => {
                let tx = tx.clone();
                device.build_input_stream(
                    stream_cfg,
                    move |data: &[f32], _| {
                        let mut out = Vec::with_capacity(data.len());
                        resampler.process_to_stereo(data, src_channels, &mut out);
                        if !out.is_empty() {
                            let _ = tx.try_send(out);
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::I16 => {
                let tx = tx.clone();
                device.build_input_stream(
                    stream_cfg,
                    move |data: &[i16], _| {
                        let f32_buf: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                        let mut out = Vec::with_capacity(f32_buf.len());
                        resampler.process_to_stereo(&f32_buf, src_channels, &mut out);
                        if !out.is_empty() {
                            let _ = tx.try_send(out);
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::I32 => {
                let tx = tx.clone();
                device.build_input_stream(
                    stream_cfg,
                    move |data: &[i32], _| {
                        let f32_buf: Vec<f32> =
                            data.iter().map(|&s| s as f32 / 2_147_483_648.0).collect();
                        let mut out = Vec::with_capacity(f32_buf.len());
                        resampler.process_to_stereo(&f32_buf, src_channels, &mut out);
                        if !out.is_empty() {
                            let _ = tx.try_send(out);
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::U16 => {
                let tx = tx.clone();
                device.build_input_stream(
                    stream_cfg,
                    move |data: &[u16], _| {
                        let f32_buf: Vec<f32> = data
                            .iter()
                            .map(|&s| (s as f32 - 32768.0) / 32768.0)
                            .collect();
                        let mut out = Vec::with_capacity(f32_buf.len());
                        resampler.process_to_stereo(&f32_buf, src_channels, &mut out);
                        if !out.is_empty() {
                            let _ = tx.try_send(out);
                        }
                    },
                    err_fn,
                    None,
                )
            }
            _ => {
                let tx = tx.clone();
                device.build_input_stream(
                    stream_cfg,
                    move |data: &[f32], _| {
                        let mut out = Vec::with_capacity(data.len());
                        resampler.process_to_stereo(data, src_channels, &mut out);
                        if !out.is_empty() {
                            let _ = tx.try_send(out);
                        }
                    },
                    err_fn,
                    None,
                )
            }
        }
    };

    let stream = match build_with(&cfg) {
        Ok(s) => s,
        Err(_) => {
            cfg.buffer_size = BufferSize::Default;
            build_with(&cfg).map_err(|e| format!("无法启动音频采集流: {}", e))?
        }
    };

    stream
        .play()
        .map_err(|e| format!("无法开始音频采集: {}", e))?;

    Ok(CaptureHandle {
        _cpal_stream: Some(stream),
        #[cfg(target_os = "macos")]
        _macos_tap: None,
    })
}

pub struct PlaybackHandle {
    _stream: Stream,
}

unsafe impl Send for PlaybackHandle {}

pub fn start_playback(
    device_id: &str,
    hw_buffer_frames: u32,
    jitter: Arc<Mutex<AdaptiveJitterBuffer>>,
    effective_gain_bits: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    levels: Arc<SharedAudioLevels>,
) -> Result<PlaybackHandle, String> {
    let _ = levels;
    let host = cpal::default_host();
    let device = if device_id == "default" || device_id.is_empty() {
        host.default_output_device()
            .ok_or_else(|| "未找到默认扬声器/输出设备".to_string())?
    } else if let Some(name) = device_id.strip_prefix("out:") {
        host.output_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.name().ok().as_deref() == Some(name))
            .or_else(|| host.default_output_device())
            .ok_or_else(|| format!("未找到输出设备: {}", name))?
    } else {
        host.default_output_device()
            .ok_or_else(|| "未找到默认输出设备".to_string())?
    };

    let default_cfg = device
        .default_output_config()
        .map_err(|e| format!("无法读取扬声器配置: {}", e))?;

    let sample_format = default_cfg.sample_format();
    let dst_channels = default_cfg.channels() as usize;
    let dst_rate = default_cfg.sample_rate().0;

    // Prefer 48kHz stereo if the device supports it, else adapt cleanly to device's native rate/channels
    let mut target_cfg: StreamConfig = default_cfg.into();
    if let Ok(mut ranges) = device.supported_output_configs() {
        if let Some(best) = ranges.find(|r| {
            r.channels() == 2
                && r.min_sample_rate().0 <= DEFAULT_SAMPLE_RATE
                && r.max_sample_rate().0 >= DEFAULT_SAMPLE_RATE
                && r.sample_format() == sample_format
        }) {
            target_cfg = best
                .with_sample_rate(SampleRate(DEFAULT_SAMPLE_RATE))
                .into();
        }
    }

    let actual_channels = target_cfg.channels as usize;
    let actual_rate = target_cfg.sample_rate.0;
    target_cfg.buffer_size = BufferSize::Fixed(hw_buffer_frames);

    let build_with = |stream_cfg: &StreamConfig| -> Result<Stream, cpal::BuildStreamError> {
        let jitter = jitter.clone();
        let effective_gain_bits = effective_gain_bits.clone();
        let muted = muted.clone();
        let levels = levels.clone();
        let err_fn = |err| eprintln!("[audio playback] stream error: {}", err);

        // Pre-allocated scratch buffers inside callback closure for zero-allocation real-time playback
        let mut stereo_48k = Vec::<f32>::with_capacity(2048);
        let mut resampled = Vec::<f32>::with_capacity(2048);
        let mut resampler = StereoResampler::new(DEFAULT_SAMPLE_RATE, actual_rate);

        let fill_f32 = move |out: &mut [f32]| {
            let out_frames = out.len() / actual_channels.max(1);
            if out_frames == 0 {
                return;
            }
            let need_48k_frames = if actual_rate == DEFAULT_SAMPLE_RATE {
                out_frames
            } else {
                ((out_frames as u64 * DEFAULT_SAMPLE_RATE as u64) / actual_rate.max(8000) as u64)
                    .max(1) as usize
            };

            stereo_48k.resize(need_48k_frames * 2, 0.0);
            let gain = f32::from_bits(effective_gain_bits.load(Ordering::Relaxed));
            let is_muted = muted.load(Ordering::Relaxed);

            if let Some(mut jb) = jitter.try_lock() {
                jb.pop_into(&mut stereo_48k, gain, is_muted);
            } else {
                stereo_48k.fill(0.0);
            }

            let (l, r, peak_db) = compute_stereo_levels(&stereo_48k);
            levels.update(l, r, peak_db);

            let src_stereo: &[f32] = if actual_rate == DEFAULT_SAMPLE_RATE {
                &stereo_48k
            } else {
                resampler.process_to_stereo(&stereo_48k, 2, &mut resampled);
                &resampled
            };

            let src_frames = src_stereo.len() / 2;
            for f in 0..out_frames {
                let (sl, sr) = if f < src_frames {
                    (src_stereo[f * 2], src_stereo[f * 2 + 1])
                } else {
                    (0.0, 0.0)
                };
                let base = f * actual_channels;
                match actual_channels {
                    1 => out[base] = (sl + sr) * 0.5,
                    2 => {
                        out[base] = sl;
                        out[base + 1] = sr;
                    }
                    n => {
                        out[base] = sl;
                        out[base + 1] = sr;
                        for ch in 2..n {
                            out[base + ch] = 0.0;
                        }
                    }
                }
            }
        };

        let _ = (dst_channels, dst_rate);

        match sample_format {
            SampleFormat::F32 => {
                let mut cb = fill_f32;
                device.build_output_stream(stream_cfg, move |data: &mut [f32], _| cb(data), err_fn, None)
            }
            SampleFormat::I16 => {
                let mut cb = fill_f32;
                let mut tmp = Vec::<f32>::with_capacity(2048);
                device.build_output_stream(
                    stream_cfg,
                    move |data: &mut [i16], _| {
                        tmp.resize(data.len(), 0.0);
                        cb(&mut tmp);
                        for (d, &s) in data.iter_mut().zip(tmp.iter()) {
                            *d = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    err_fn,
                    None,
                )
            }
            SampleFormat::U16 => {
                let mut cb = fill_f32;
                let mut tmp = Vec::<f32>::with_capacity(2048);
                device.build_output_stream(
                    stream_cfg,
                    move |data: &mut [u16], _| {
                        tmp.resize(data.len(), 0.0);
                        cb(&mut tmp);
                        for (d, &s) in data.iter_mut().zip(tmp.iter()) {
                            *d = ((s.clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0) as u16;
                        }
                    },
                    err_fn,
                    None,
                )
            }
            _ => {
                let mut cb = fill_f32;
                device.build_output_stream(stream_cfg, move |data: &mut [f32], _| cb(data), err_fn, None)
            }
        }
    };

    let stream = match build_with(&target_cfg) {
        Ok(s) => s,
        Err(_) => {
            target_cfg.buffer_size = BufferSize::Default;
            build_with(&target_cfg).map_err(|e| format!("无法启动扬声器播放流: {}", e))?
        }
    };

    stream
        .play()
        .map_err(|e| format!("无法启动扬声器输出: {}", e))?;

    Ok(PlaybackHandle { _stream: stream })
}

// ---------------- macOS Native System Audio Process Tap FFI ----------------

#[cfg(target_os = "macos")]
mod macos_tap_ffi {
    use super::*;
    use std::ffi::c_void;

    #[repr(C)]
    pub struct NvMacosTap {
        _private: [u8; 0],
    }

    type TapCallback = extern "C" fn(
        samples: *const f32,
        sample_count: u32,
        sample_rate: u32,
        channels: u32,
        userdata: *mut c_void,
    );

    extern "C" {
        fn nv_macos_tap_start(
            callback: TapCallback,
            userdata: *mut c_void,
            out_status: *mut i32,
        ) -> *mut NvMacosTap;
        fn nv_macos_tap_stop(ctx: *mut NvMacosTap);
    }

    struct TapUserdata {
        tx: Sender<Vec<f32>>,
        resampler: StereoResampler,
    }

    extern "C" fn tap_trampoline(
        samples: *const f32,
        sample_count: u32,
        sample_rate: u32,
        channels: u32,
        userdata: *mut c_void,
    ) {
        if samples.is_null() || sample_count == 0 || userdata.is_null() {
            return;
        }
        unsafe {
            let data = std::slice::from_raw_parts(samples, sample_count as usize);
            let ctx = &mut *(userdata as *mut TapUserdata);
            ctx.resampler.set_rates(sample_rate, DEFAULT_SAMPLE_RATE);
            let mut out = Vec::with_capacity(sample_count as usize);
            ctx.resampler
                .process_to_stereo(data, channels.max(1) as usize, &mut out);
            if !out.is_empty() {
                let _ = ctx.tx.try_send(out);
            }
        }
    }

    pub struct MacosTapGuard {
        raw: *mut NvMacosTap,
        userdata: *mut TapUserdata,
    }

    impl Drop for MacosTapGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.raw.is_null() {
                    nv_macos_tap_stop(self.raw);
                }
                if !self.userdata.is_null() {
                    let _ = Box::from_raw(self.userdata);
                }
            }
        }
    }

    pub fn start_macos_system_tap(
        tx: Sender<Vec<f32>>,
        _levels: Arc<SharedAudioLevels>,
    ) -> Result<CaptureHandle, String> {
        let ud = Box::into_raw(Box::new(TapUserdata {
            tx,
            resampler: StereoResampler::new(DEFAULT_SAMPLE_RATE, DEFAULT_SAMPLE_RATE),
        }));
        let mut status: i32 = 0;
        let raw = unsafe { nv_macos_tap_start(tap_trampoline, ud as *mut c_void, &mut status) };
        if raw.is_null() {
            unsafe {
                let _ = Box::from_raw(ud);
            }
            return Err(format!(
                "无法开启 macOS 系统声音内录 (错误码 {})。请在“系统设置 → 隐私与安全性 → 仅系统音频录制”中允许 NetVoice，或选择其它音频输入设备。",
                status
            ));
        }
        Ok(CaptureHandle {
            _cpal_stream: None,
            _macos_tap: Some(MacosTapGuard { raw, userdata: ud }),
        })
    }
}

#[cfg(target_os = "macos")]
use macos_tap_ffi::{start_macos_system_tap, MacosTapGuard};
