/// Audio DSP helpers: channel downmix/upmix, linear resampler, and stereo VU metering.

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

/// Compute normalized left/right level meter values in [0.0, 1.0] using perceptual dB scaling.
pub fn compute_stereo_levels(interleaved_stereo: &[f32]) -> (f32, f32) {
    if interleaved_stereo.len() < 2 {
        return (0.0, 0.0);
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
    // Blend RMS and Peak and map -54dB..0dB -> 0.0..1.0 for lively Apple-style meters
    let to_meter = |rms: f32, peak: f32| -> f32 {
        let blended = rms * 0.65 + peak * 0.35;
        if blended < 1e-4 {
            return 0.0;
        }
        let db = 20.0 * blended.log10();
        ((db + 54.0) / 54.0).clamp(0.0, 1.0)
    };
    (to_meter(rms_l, peak_l), to_meter(rms_r, peak_r))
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
}
