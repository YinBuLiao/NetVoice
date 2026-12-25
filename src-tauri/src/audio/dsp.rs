/// Audio DSP helpers: channel downmix/upmix, linear resampler, transparent soft-knee limiter,
/// and stereo VU metering.

pub struct StereoResampler {
    src_rate: u32,
    dst_rate: u32,
    pos: f64,
    prev_l: f32,
    prev_r: f32,
    has_prev: bool,
}

impl StereoResampler {
    pub fn new(src_rate: u32, dst_rate: u32) -> Self {
        Self {
            src_rate: src_rate.max(8000),
            dst_rate: dst_rate.max(8000),
            pos: 0.0,
            prev_l: 0.0,
            prev_r: 0.0,
            has_prev: false,
        }
    }

    pub fn set_rates(&mut self, src_rate: u32, dst_rate: u32) {
        if self.src_rate != src_rate || self.dst_rate != dst_rate {
            self.src_rate = src_rate.max(8000);
            self.dst_rate = dst_rate.max(8000);
            self.pos = 0.0;
            self.has_prev = false;
        }
    }

    /// Convert arbitrary interleaved channels (`src_channels`) to interleaved stereo f32 at `dst_rate`.
    pub fn process_to_stereo(&mut self, input: &[f32], src_channels: usize, out: &mut Vec<f32>) {
        out.clear();
        if input.is_empty() || src_channels == 0 {
            return;
        }
        let frames = input.len() / src_channels;
        if frames == 0 {
            return;
        }

        // Fast path: already stereo and matching sample rate (common 48kHz stereo gaming case!)
        if src_channels == 2 && self.src_rate == self.dst_rate {
            out.extend_from_slice(&input[..frames * 2]);
            return;
        }

        // First convert to stereo frames
        let mut stereo = Vec::with_capacity(frames * 2);
        for f in 0..frames {
            let base = f * src_channels;
            let (l, r) = match src_channels {
                1 => (input[base], input[base]),
                2 => (input[base], input[base + 1]),
                // 5.1 / 7.1 surround downmix (FL, FR, C, LFE, RL, RR, ...)
                n if n >= 6 => {
                    let fl = input[base];
                    let fr = input[base + 1];
                    let c = input[base + 2] * 0.707;
                    let rl = input[base + 4] * 0.5;
                    let rr = input[base + 5] * 0.5;
                    ((fl + c + rl).clamp(-1.0, 1.0), (fr + c + rr).clamp(-1.0, 1.0))
                }
                _ => (input[base], input[base + 1]),
            };
            stereo.push(l);
            stereo.push(r);
        }

        if self.src_rate == self.dst_rate {
            out.extend_from_slice(&stereo);
            return;
        }

        let step = self.src_rate as f64 / self.dst_rate as f64;
        let est_out_frames = ((frames as f64 / step).ceil() as usize) + 4;
        out.reserve(est_out_frames * 2);

        let mut p = self.pos;
        let max_pos = (frames - 1) as f64;
        while p < frames as f64 {
            let (l, r) = if p < 0.0 && self.has_prev {
                let frac = (p + 1.0) as f32;
                let l = self.prev_l + (stereo[0] - self.prev_l) * frac;
                let r = self.prev_r + (stereo[1] - self.prev_r) * frac;
                (l, r)
            } else {
                let idx = (p.max(0.0).floor() as usize).min(frames - 1);
                let next = (idx + 1).min(frames - 1);
                let frac = (p - idx as f64).clamp(0.0, 1.0) as f32;
                let l0 = stereo[idx * 2];
                let r0 = stereo[idx * 2 + 1];
                let l1 = stereo[next * 2];
                let r1 = stereo[next * 2 + 1];
                (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
            };
            out.push(l);
            out.push(r);
            p += step;
            if p > max_pos + 1.0 {
                break;
            }
        }

        self.prev_l = stereo[(frames - 1) * 2];
        self.prev_r = stereo[(frames - 1) * 2 + 1];
        self.has_prev = true;
        self.pos = p - frames as f64;
    }
}

/// Transparent stereo peak limiter + soft-knee clipper.
/// Allows clean high-gain loudness boost (up to +28 dB) without harsh digital distortion.
pub struct SoftLimiter {
    env: f32,
    attack_coeff: f32,
    release_coeff: f32,
    ceiling: f32,
}

impl SoftLimiter {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(8000) as f32;
        // Ultra-fast 0.4ms attack catches transients; smooth 65ms release avoids pumping
        let attack_coeff = (-1.0 / (0.0004 * sr)).exp();
        let release_coeff = (-1.0 / (0.065 * sr)).exp();
        Self {
            env: 0.0,
            attack_coeff,
            release_coeff,
            ceiling: 0.92,
        }
    }

    pub fn reset(&mut self) {
        self.env = 0.0;
    }

    /// Apply linear `gain` to stereo frame `(l, r)` with smooth dynamic limiting and soft clip.
    #[inline]
    pub fn process_frame(&mut self, l: f32, r: f32, gain: f32) -> (f32, f32) {
        if gain <= 0.0001 {
            self.env *= self.release_coeff;
            return (0.0, 0.0);
        }
        let gl = l * gain;
        let gr = r * gain;
        let peak = gl.abs().max(gr.abs());

        if peak > self.env {
            self.env = self.attack_coeff * self.env + (1.0 - self.attack_coeff) * peak;
        } else {
            self.env = self.release_coeff * self.env + (1.0 - self.release_coeff) * peak;
        }

        let gr_gain = if self.env > self.ceiling {
            self.ceiling / self.env
        } else {
            1.0
        };

        let mut out_l = gl * gr_gain;
        let mut out_r = gr * gr_gain;

        // Final gentle tanh safety curve above 0.92 to ensure absolute zero harsh clipping
        if out_l.abs() > 0.92 {
            out_l = 0.98 * (out_l / 0.98).tanh();
        }
        if out_r.abs() > 0.92 {
            out_r = 0.98 * (out_r / 0.98).tanh();
        }
        (out_l.clamp(-0.99, 0.99), out_r.clamp(-0.99, 0.99))
    }
}

/// Compute normalized left/right level meter values in [0.0, 1.0] and raw peak dBFS.
pub fn compute_stereo_levels(interleaved_stereo: &[f32]) -> (f32, f32, f32) {
    if interleaved_stereo.len() < 2 {
        return (0.0, 0.0, -96.0);
    }
    let mut sum_l = 0.0f32;
    let mut sum_r = 0.0f32;
    let mut peak_l = 0.0f32;
    let mut peak_r = 0.0f32;
    let frames = interleaved_stereo.len() / 2;
    for chunk in interleaved_stereo.chunks_exact(2) {
        let l = chunk[0].abs();
        let r = chunk[1].abs();
        sum_l += l * l;
        sum_r += r * r;
        if l > peak_l {
            peak_l = l;
        }
        if r > peak_r {
            peak_r = r;
        }
    }
    let rms_l = (sum_l / frames as f32).sqrt();
    let rms_r = (sum_r / frames as f32).sqrt();
    let max_peak = peak_l.max(peak_r);
    let peak_db = if max_peak < 1e-5 {
        -96.0
    } else {
        (20.0 * max_peak.log10()).clamp(-96.0, 0.0)
    };
    let to_meter = |rms: f32, peak: f32| -> f32 {
        let blended = rms * 0.65 + peak * 0.35;
        if blended < 1e-4 {
            return 0.0;
        }
        let db = 20.0 * blended.log10();
        ((db + 54.0) / 54.0).clamp(0.0, 1.0)
    };
    (to_meter(rms_l, peak_l), to_meter(rms_r, peak_r), peak_db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_44100_to_48000() {
        let mut r = StereoResampler::new(44100, 48000);
        let input = vec![0.25f32; 441 * 2];
        let mut out = Vec::new();
        r.process_to_stereo(&input, 2, &mut out);
        let out_frames = out.len() / 2;
        assert!((out_frames as i32 - 480).abs() <= 2);
        assert!((out[10] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn limiter_boosts_quiet_and_tames_loud() {
        let mut lim = SoftLimiter::new(48000);
        // Quiet signal boosted 8x stays cleanly amplified
        let (ql, qr) = lim.process_frame(0.05, 0.05, 8.0);
        assert!((ql - 0.4).abs() < 0.02);
        assert!((qr - 0.4).abs() < 0.02);

        // Loud signal boosted 8x is smoothly limited below 1.0 without NaN or hard clip overflow
        let mut last = 0.0f32;
        for _ in 0..200 {
            let (l, _) = lim.process_frame(0.8, 0.8, 8.0);
            assert!(l.abs() <= 0.99);
            last = l;
        }
        assert!(last > 0.7 && last <= 0.99);
    }
}
