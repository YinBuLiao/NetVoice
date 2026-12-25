use crate::audio::dsp::SoftLimiter;
use std::collections::VecDeque;

/// Ultra-low-latency adaptive jitter buffer for interleaved stereo f32 frames at 48kHz.
///
/// Features:
/// - Smooth pre-buffering to `target_frames` before audio starts playing
/// - Automatic clock-drift compensation via subtle micro-resampling (imperceptible <0.06% pitch shift)
/// - Hard latency cap: if Wi-Fi bursts pile up past `max_frames`, gently resets to `target_frames`
/// - Smooth fade-out PLC on packet underruns to avoid audible pops/clicks
pub struct AdaptiveJitterBuffer {
    sample_rate: u32,
    target_frames: usize,
    max_frames: usize,
    ring: VecDeque<f32>, // interleaved stereo samples (len = frames * 2)
    primed: bool,
    avg_fill_frames: f64,
    drift_phase: f64,
    last_l: f32,
    last_r: f32,
    underrun_fade: f32,
    last_seq: Option<u32>,
    limiter: SoftLimiter,
    pub received_packets: u64,
    pub lost_packets: u64,
    pub underrun_events: u64,
}

impl AdaptiveJitterBuffer {
    pub fn new(sample_rate: u32, target_ms: u32, max_ms: u32) -> Self {
        let sr = sample_rate.max(8000);
        let target_frames = ((sr as u64 * target_ms as u64) / 1000) as usize;
        let max_frames = ((sr as u64 * max_ms.max(target_ms + 12) as u64) / 1000) as usize;
        Self {
            sample_rate: sr,
            target_frames: target_frames.max(96),
            max_frames: max_frames.max(target_frames * 2),
            ring: VecDeque::with_capacity(max_frames * 2 * 2),
            primed: false,
            avg_fill_frames: target_frames as f64,
            drift_phase: 0.0,
            last_l: 0.0,
            last_r: 0.0,
            underrun_fade: 0.0,
            last_seq: None,
            limiter: SoftLimiter::new(sr),
            received_packets: 0,
            lost_packets: 0,
            underrun_events: 0,
        }
    }

    pub fn reconfigure(&mut self, target_ms: u32, max_ms: u32) {
        self.target_frames = ((self.sample_rate as u64 * target_ms as u64) / 1000).max(96) as usize;
        self.max_frames = ((self.sample_rate as u64 * max_ms.max(target_ms + 12) as u64) / 1000)
            .max((self.target_frames * 2) as u64) as usize;
        self.avg_fill_frames = self.target_frames as f64;
    }

    pub fn clear(&mut self) {
        self.ring.clear();
        self.primed = false;
        self.last_seq = None;
        self.drift_phase = 0.0;
        self.underrun_fade = 0.0;
        self.limiter.reset();
    }

    pub fn buffered_frames(&self) -> usize {
        self.ring.len() / 2
    }

    pub fn buffered_ms(&self) -> f32 {
        (self.buffered_frames() as f32 * 1000.0) / self.sample_rate as f32
    }

    pub fn push_packet(&mut self, seq: u32, stereo_samples: &[f32]) {
        if stereo_samples.len() < 2 {
            return;
        }
        self.received_packets += 1;

        if let Some(prev) = self.last_seq {
            let diff = seq.wrapping_sub(prev);
            if diff == 0 || diff > 0x8000_0000 {
                // Duplicate or very late out-of-order packet: drop to avoid adding latency
                return;
            }
            if diff > 1 && diff < 64 {
                self.lost_packets += (diff - 1) as u64;
            } else if diff >= 64 {
                // New stream or long pause: reset buffer cleanly
                self.ring.clear();
                self.primed = false;
                self.avg_fill_frames = self.target_frames as f64;
            }
        }
        self.last_seq = Some(seq);

        self.ring.extend(stereo_samples.iter().copied());

        // Enforce hard latency cap so latency never builds up after Wi-Fi bursts
        let cur_frames = self.buffered_frames();
        if cur_frames > self.max_frames {
            let drop_frames = cur_frames.saturating_sub(self.target_frames);
            for _ in 0..(drop_frames * 2) {
                self.ring.pop_front();
            }
            self.avg_fill_frames = self.target_frames as f64;
        }
    }

    /// Fill `out` (interleaved stereo f32) for the audio playback callback.
    /// Applies gain & mute cleanly and compensates for sender/receiver crystal clock drift.
    pub fn pop_into(&mut self, out: &mut [f32], volume: f32, muted: bool) {
        let out_frames = out.len() / 2;
        if out_frames == 0 {
            return;
        }

        let cur_frames = self.buffered_frames();
        if !self.primed {
            if cur_frames < self.target_frames {
                out.fill(0.0);
                return;
            }
            self.primed = true;
            self.avg_fill_frames = cur_frames as f64;
        }

        // Exponential moving average of buffer occupancy for smooth drift detection
        self.avg_fill_frames = self.avg_fill_frames * 0.96 + (cur_frames as f64) * 0.04;

        // Compute gentle drift correction rate (within +-0.08%, completely inaudible)
        let error = self.avg_fill_frames - self.target_frames as f64;
        let deadband = (self.target_frames as f64 * 0.25).max(48.0);
        let rate = if error > deadband {
            1.0 + ((error - deadband) / (self.sample_rate as f64 * 4.0)).min(0.0008)
        } else if error < -deadband {
            1.0 - ((-error - deadband) / (self.sample_rate as f64 * 4.0)).min(0.0008)
        } else {
            1.0
        };

        let gain = if muted { 0.0 } else { volume.clamp(0.0, 26.0) };

        for f in 0..out_frames {
            if self.ring.len() >= 2 {
                // Consume 1 frame (or occasionally skip/repeat 1 sample for micro drift correction)
                self.drift_phase += rate;
                let mut consume = self.drift_phase.floor() as usize;
                self.drift_phase -= consume as f64;

                let mut l = self.last_l;
                let mut r = self.last_r;
                if consume == 0 {
                    // Gently stretch: peek next and average with last
                    if self.ring.len() >= 2 {
                        l = (self.last_l + self.ring[0]) * 0.5;
                        r = (self.last_r + self.ring[1]) * 0.5;
                    }
                } else {
                    while consume > 0 && self.ring.len() >= 2 {
                        l = self.ring.pop_front().unwrap_or(0.0);
                        r = self.ring.pop_front().unwrap_or(0.0);
                        consume -= 1;
                    }
                }
                self.last_l = l;
                self.last_r = r;
                self.underrun_fade = 1.0;

                let (ol, or) = self.limiter.process_frame(l, r, gain);
                out[f * 2] = ol;
                out[f * 2 + 1] = or;
            } else {
                // Buffer empty: smooth fade-out over ~2ms to eliminate clicks, then re-prime
                if self.underrun_fade > 0.001 {
                    self.underrun_fade *= 0.94;
                    let (ol, or) = self
                        .limiter
                        .process_frame(self.last_l * self.underrun_fade, self.last_r * self.underrun_fade, gain);
                    out[f * 2] = ol;
                    out[f * 2 + 1] = or;
                } else {
                    out[f * 2] = 0.0;
                    out[f * 2 + 1] = 0.0;
                }
                if self.primed {
                    self.primed = false;
                    self.underrun_events += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_buffer_primes_and_caps_latency() {
        let mut jb = AdaptiveJitterBuffer::new(48_000, 10, 30);
        // Push 15ms of audio (6 packets of 2.5ms = 120 frames = 240 samples)
        let pkt = vec![0.4f32; 240];
        for seq in 1..=6 {
            jb.push_packet(seq, &pkt);
        }
        assert!(jb.buffered_ms() >= 14.5);

        let mut out = vec![0.0f32; 240];
        jb.pop_into(&mut out, 1.0, false);
        assert!((out[10] - 0.4).abs() < 0.02);

        // Flood 100ms of packets -> should hard-cap back to ~target (10ms)
        for seq in 7..=50 {
            jb.push_packet(seq, &pkt);
        }
        assert!(jb.buffered_ms() <= 31.0);
    }
}
