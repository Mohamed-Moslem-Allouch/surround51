//! Real-time, zero-allocation 5.1 surround upmixer DSP running inside `surround51_apo.dll`.
//!
//! Standard Windows 5.1 channel order:
//! `0: FL, 1: FR, 2: C, 3: LFE, 4: RL/SL, 5: RR/SR`

use std::f32::consts::{FRAC_1_SQRT_2, PI};

use crate::shared::{DspSnapshot, ModeCode};

/// Fixed maximum delay buffer size (supports up to 192 kHz @ ~21 ms with zero heap allocation in RT).
const MAX_DELAY_SAMPLES: usize = 4096;

#[derive(Clone, Debug)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
    last_hz: f32,
    last_sr: f32,
}

impl Biquad {
    fn lowpass(sample_rate: f32, cutoff_hz: f32) -> Self {
        let mut f = Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
            last_hz: 0.0,
            last_sr: 0.0,
        };
        f.set_lowpass(sample_rate, cutoff_hz);
        f
    }

    fn highpass(sample_rate: f32, cutoff_hz: f32) -> Self {
        let mut f = Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
            last_hz: 0.0,
            last_sr: 0.0,
        };
        f.set_highpass(sample_rate, cutoff_hz);
        f
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    fn set_lowpass(&mut self, sample_rate: f32, cutoff_hz: f32) {
        let sr = sample_rate.max(8_000.0);
        let fc = cutoff_hz.clamp(20.0, sr * 0.45);
        if (fc - self.last_hz).abs() < 0.05 && (sr - self.last_sr).abs() < 0.5 {
            return;
        }
        let w0 = 2.0 * PI * fc / sr;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        self.b0 = ((1.0 - cos_w0) * 0.5) / a0;
        self.b1 = (1.0 - cos_w0) / a0;
        self.b2 = self.b0;
        self.a1 = (-2.0 * cos_w0) / a0;
        self.a2 = (1.0 - alpha) / a0;
        self.last_hz = fc;
        self.last_sr = sr;
    }

    fn set_highpass(&mut self, sample_rate: f32, cutoff_hz: f32) {
        let sr = sample_rate.max(8_000.0);
        let fc = cutoff_hz.clamp(20.0, sr * 0.45);
        if (fc - self.last_hz).abs() < 0.05 && (sr - self.last_sr).abs() < 0.5 {
            return;
        }
        let w0 = 2.0 * PI * fc / sr;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        self.b0 = ((1.0 + cos_w0) * 0.5) / a0;
        self.b1 = -(1.0 + cos_w0) / a0;
        self.b2 = self.b0;
        self.a1 = (-2.0 * cos_w0) / a0;
        self.a2 = (1.0 - alpha) / a0;
        self.last_hz = fc;
        self.last_sr = sr;
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        if self.z1.abs() < 1e-24 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-24 {
            self.z2 = 0.0;
        }
        y
    }
}

/// Smooth soft-clipper: transparent up to 0.92, asymptotically capped at 0.992 (-0.07 dBFS).
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    const KNEE: f32 = 0.92;
    const CEILING: f32 = 0.992;
    const HEADROOM: f32 = CEILING - KNEE;
    let ax = x.abs();
    if ax <= KNEE {
        x
    } else {
        let excess = (ax - KNEE) / HEADROOM;
        x.signum() * (KNEE + HEADROOM * excess.tanh())
    }
}

/// Real-time 5.1 surround upmixer for in-place 6-channel float32 buffers.
pub struct SurroundUpmixer {
    sample_rate: f32,
    lfe_lpf: Biquad,
    surr_hpf_l: Biquad,
    surr_hpf_r: Biquad,
    delay_l: [f32; MAX_DELAY_SAMPLES],
    delay_r: [f32; MAX_DELAY_SAMPLES],
    delay_len: usize,
    delay_pos: usize,
    aux_energy_env: f32,
    discrete_blend: f32,
    enabled_blend: f32,
    true_51_detected: bool,
}

impl SurroundUpmixer {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8_000.0);
        let delay_len = ((sr * 0.012).round() as usize).clamp(1, MAX_DELAY_SAMPLES);
        Self {
            sample_rate: sr,
            lfe_lpf: Biquad::lowpass(sr, 90.0),
            surr_hpf_l: Biquad::highpass(sr, 120.0),
            surr_hpf_r: Biquad::highpass(sr, 120.0),
            delay_l: [0.0; MAX_DELAY_SAMPLES],
            delay_r: [0.0; MAX_DELAY_SAMPLES],
            delay_len,
            delay_pos: 0,
            aux_energy_env: 0.0,
            discrete_blend: 0.0,
            enabled_blend: 1.0,
            true_51_detected: false,
        }
    }

    pub fn reconfigure(&mut self, sample_rate: f32) {
        let sr = sample_rate.max(8_000.0);
        self.sample_rate = sr;
        self.delay_len = ((sr * 0.012).round() as usize).clamp(1, MAX_DELAY_SAMPLES);
        self.lfe_lpf.set_lowpass(sr, 90.0);
        self.surr_hpf_l.set_highpass(sr, 120.0);
        self.surr_hpf_r.set_highpass(sr, 120.0);
        self.reset();
    }

    pub fn reset(&mut self) {
        self.lfe_lpf.reset();
        self.surr_hpf_l.reset();
        self.surr_hpf_r.reset();
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
        self.delay_pos = 0;
        self.aux_energy_env = 0.0;
        self.discrete_blend = 0.0;
        self.true_51_detected = false;
    }

    pub fn is_true_51_detected(&self) -> bool {
        self.true_51_detected
    }

    /// Processes a single 6-channel `[FL, FR, C, LFE, RL/SL, RR/SR]` frame in place.
    #[inline]
    pub fn process_frame(&mut self, frame: &mut [f32; 6], cfg: &DspSnapshot) {
        self.lfe_lpf
            .set_lowpass(self.sample_rate, cfg.lfe_crossover_hz);

        // Detect whether upstream Windows apps are already delivering discrete 5.1 audio
        // (non-zero energy in C, LFE, RL/SL, or RR/SR).
        let aux_sq = (frame[2] * frame[2]
            + frame[3] * frame[3]
            + frame[4] * frame[4]
            + frame[5] * frame[5])
            * 0.25;
        let env_coeff = if aux_sq > self.aux_energy_env {
            1.0 - (-1.0 / (self.sample_rate * 0.005)).exp()
        } else {
            1.0 - (-1.0 / (self.sample_rate * 0.35)).exp()
        };
        self.aux_energy_env += env_coeff * (aux_sq - self.aux_energy_env);
        self.true_51_detected = self.aux_energy_env > 1e-8;

        let l = frame[0];
        let r = frame[1];
        let mid = 0.5 * (l + r);
        let lfe = self.lfe_lpf.process(mid) * cfg.lfe_gain;

        // Keep matrix filter state warm so toggling modes is click-free.
        let side = 0.5 * (l - r);
        let delayed_l = self.delay_l[self.delay_pos];
        let delayed_r = self.delay_r[self.delay_pos];
        self.delay_l[self.delay_pos] = side;
        self.delay_r[self.delay_pos] = -side;
        self.delay_pos += 1;
        if self.delay_pos >= self.delay_len {
            self.delay_pos = 0;
        }
        let matrix_sl = self.surr_hpf_l.process(delayed_l) * cfg.surround_gain;
        let matrix_sr = self.surr_hpf_r.process(delayed_r) * cfg.surround_gain;

        let upmixed = match cfg.mode {
            ModeCode::AllChannelStereo | ModeCode::Auto => [
                l,
                r,
                mid * cfg.center_gain,
                lfe,
                l * cfg.surround_gain,
                r * cfg.surround_gain,
            ],
            ModeCode::SurroundMatrix => [
                l - 0.15 * mid,
                r - 0.15 * mid,
                mid * cfg.center_gain,
                lfe,
                matrix_sl,
                matrix_sr,
            ],
        };

        // Smooth 20 ms crossfades prevent clicks when toggling 5.1 or switching to discrete 5.1.
        let step = 1.0 / (self.sample_rate * 0.020).max(1.0);

        let target_discrete = if cfg.mode == ModeCode::Auto && self.true_51_detected {
            1.0
        } else {
            0.0
        };
        if self.discrete_blend < target_discrete {
            self.discrete_blend = (self.discrete_blend + step).min(target_discrete);
        } else if self.discrete_blend > target_discrete {
            self.discrete_blend = (self.discrete_blend - step).max(target_discrete);
        }

        let target_enabled = if cfg.enabled { 1.0 } else { 0.0 };
        if self.enabled_blend < target_enabled {
            self.enabled_blend = (self.enabled_blend + step).min(target_enabled);
        } else if self.enabled_blend > target_enabled {
            self.enabled_blend = (self.enabled_blend - step).max(target_enabled);
        }

        // Effective wet amount: 1.0 when enabled and not passing through discrete 5.1.
        let wet = self.enabled_blend * (1.0 - self.discrete_blend);
        if wet <= 0.0 {
            return;
        }
        let dry = 1.0 - wet;
        for (dst, &u) in frame.iter_mut().zip(&upmixed) {
            *dst = soft_clip(*dst * dry + u * wet);
        }
    }

    /// Processes an interleaved float32 buffer of `frame_count` frames with `channels >= 6`.
    pub fn process_buffer(&mut self, buf: &mut [f32], channels: usize, cfg: &DspSnapshot) {
        if channels < 6 {
            return;
        }
        for chunk in buf.chunks_exact_mut(channels) {
            let mut f = [chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5]];
            self.process_frame(&mut f, cfg);
            chunk[..6].copy_from_slice(&f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_channel_stereo_populates_all_6_speakers() {
        let mut up = SurroundUpmixer::new(48_000.0);
        let cfg = DspSnapshot::default();
        let mut frame = [0.6, -0.2, 0.0, 0.0, 0.0, 0.0];
        up.process_frame(&mut frame, &cfg);
        assert!((frame[0] - 0.6).abs() < 1e-5);
        assert!((frame[1] + 0.2).abs() < 1e-5);
        assert!((frame[2] - 0.2 * 0.70).abs() < 1e-5);
        assert!((frame[4] - 0.6).abs() < 1e-5);
        assert!((frame[5] + 0.2).abs() < 1e-5);
    }

    #[test]
    fn auto_mode_preserves_discrete_51_signal() {
        let mut up = SurroundUpmixer::new(48_000.0);
        let cfg = DspSnapshot {
            mode: ModeCode::Auto,
            ..Default::default()
        };
        let discrete = [0.2, -0.2, 0.4, 0.3, -0.5, 0.6];
        let mut frame = discrete;
        for _ in 0..2000 {
            frame = discrete;
            up.process_frame(&mut frame, &cfg);
        }
        assert!(up.is_true_51_detected());
        for (got, expected) in frame.iter().zip(discrete) {
            assert!((got - expected).abs() < 1e-3);
        }
    }

    #[test]
    fn lfe_lowpass_passes_40hz_and_attenuates_1khz() {
        let sr = 48_000.0f32;
        let cfg = DspSnapshot::default();
        let measure = |hz: f32| -> f32 {
            let mut up = SurroundUpmixer::new(sr);
            let mut sum = 0.0f32;
            for n in 0..4800 {
                let s = (2.0 * PI * hz * n as f32 / sr).sin() * 0.5;
                let mut f = [s, s, 0.0, 0.0, 0.0, 0.0];
                up.process_frame(&mut f, &cfg);
                if n >= 1200 {
                    sum += f[3] * f[3];
                }
            }
            (sum / 3600.0).sqrt()
        };
        let low = measure(40.0);
        let high = measure(1_000.0);
        assert!(low > 0.30 && high < 0.01);
    }

    #[test]
    fn bypass_crossfades_cleanly_to_passthrough() {
        let mut up = SurroundUpmixer::new(48_000.0);
        let cfg = DspSnapshot {
            enabled: false,
            ..Default::default()
        };
        let mut frame = [0.5, -0.5, 0.0, 0.0, 0.0, 0.0];
        for _ in 0..1500 {
            frame = [0.5, -0.5, 0.0, 0.0, 0.0, 0.0];
            up.process_frame(&mut frame, &cfg);
        }
        assert!((frame[0] - 0.5).abs() < 1e-5);
        assert_eq!(frame[2], 0.0);
        assert_eq!(frame[4], 0.0);
    }
}
