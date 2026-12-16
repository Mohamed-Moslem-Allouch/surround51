//! Real-time, zero-allocation 5.1 & 7.1 surround upmixer DSP running inside `surround51_apo.dll`.
//!
//! Standard Windows multi-channel order:
//! - 5.1 (6 ch): `0: FL, 1: FR, 2: C, 3: LFE, 4: RL/SL, 5: RR/SR`
//! - 7.1 (8 ch): `0: FL, 1: FR, 2: C, 3: LFE, 4: BL, 5: BR, 6: SL, 7: SR`

use std::f64::consts::{FRAC_1_SQRT_2, PI};

use crate::shared::{DspSnapshot, ModeCode};

/// Fixed maximum delay buffer size (supports up to 192 kHz @ ~21 ms with zero heap allocation in RT).
const MAX_DELAY_SAMPLES: usize = 4096;

/// 64-bit double-precision Direct Form II Transposed biquad filter.
///
/// Using `f64` with the half-angle identity (`1 - cos(w0) = 2 * sin^2(w0/2)`) eliminates
/// floating-point cancellation for low crossover frequencies (40–200 Hz) at 192 kHz.
#[derive(Clone, Debug)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
    last_hz: f64,
    last_sr: f64,
}

impl Biquad {
    fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
            last_hz: 0.0,
            last_sr: 0.0,
        }
    }

    fn lowpass(sample_rate: f32, cutoff_hz: f32) -> Self {
        let mut f = Self::identity();
        f.set_lowpass(sample_rate, cutoff_hz);
        f
    }

    fn highpass(sample_rate: f32, cutoff_hz: f32) -> Self {
        let mut f = Self::identity();
        f.set_highpass(sample_rate, cutoff_hz);
        f
    }

    /// Second-order all-pass filter (unit magnitude at all frequencies, 180° phase shift at `center_hz`).
    fn allpass(sample_rate: f32, center_hz: f32, q: f32) -> Self {
        let mut f = Self::identity();
        f.set_allpass(sample_rate, center_hz, q);
        f
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    fn set_lowpass(&mut self, sample_rate: f32, cutoff_hz: f32) {
        let sr = (sample_rate as f64).max(8_000.0);
        let fc = (cutoff_hz as f64).clamp(20.0, sr * 0.45);
        if (fc - self.last_hz).abs() < 0.05 && (sr - self.last_sr).abs() < 0.5 {
            return;
        }
        let w0 = 2.0 * PI * fc / sr;
        let sin_half = (0.5 * w0).sin();
        let one_minus_cos = 2.0 * sin_half * sin_half;
        let cos_w0 = 1.0 - one_minus_cos;
        let alpha = w0.sin() / (2.0 * FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        self.b0 = (one_minus_cos * 0.5) / a0;
        self.b1 = one_minus_cos / a0;
        self.b2 = self.b0;
        self.a1 = (-2.0 * cos_w0) / a0;
        self.a2 = (1.0 - alpha) / a0;
        self.last_hz = fc;
        self.last_sr = sr;
    }

    fn set_highpass(&mut self, sample_rate: f32, cutoff_hz: f32) {
        let sr = (sample_rate as f64).max(8_000.0);
        let fc = (cutoff_hz as f64).clamp(20.0, sr * 0.45);
        if (fc - self.last_hz).abs() < 0.05 && (sr - self.last_sr).abs() < 0.5 {
            return;
        }
        let w0 = 2.0 * PI * fc / sr;
        let cos_half = (0.5 * w0).cos();
        let one_plus_cos = 2.0 * cos_half * cos_half;
        let cos_w0 = one_plus_cos - 1.0;
        let alpha = w0.sin() / (2.0 * FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        self.b0 = (one_plus_cos * 0.5) / a0;
        self.b1 = -one_plus_cos / a0;
        self.b2 = self.b0;
        self.a1 = (-2.0 * cos_w0) / a0;
        self.a2 = (1.0 - alpha) / a0;
        self.last_hz = fc;
        self.last_sr = sr;
    }

    fn set_allpass(&mut self, sample_rate: f32, center_hz: f32, q: f32) {
        let sr = (sample_rate as f64).max(8_000.0);
        let fc = (center_hz as f64).clamp(40.0, sr * 0.45);
        if (fc - self.last_hz).abs() < 0.05 && (sr - self.last_sr).abs() < 0.5 {
            return;
        }
        let w0 = 2.0 * PI * fc / sr;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * (q as f64).max(0.25));
        let a0 = 1.0 + alpha;
        self.b0 = (1.0 - alpha) / a0;
        self.b1 = (-2.0 * cos_w0) / a0;
        self.b2 = (1.0 + alpha) / a0;
        self.a1 = (-2.0 * cos_w0) / a0;
        self.a2 = (1.0 - alpha) / a0;
        self.last_hz = fc;
        self.last_sr = sr;
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let xd = if x.is_finite() { x as f64 } else { 0.0 };
        if !self.z1.is_finite() || !self.z2.is_finite() {
            self.z1 = 0.0;
            self.z2 = 0.0;
        }
        let y = self.b0 * xd + self.z1;
        self.z1 = self.b1 * xd - self.a1 * y + self.z2;
        self.z2 = self.b2 * xd - self.a2 * y;
        if !self.z1.is_finite() || self.z1.abs() < 1e-30 {
            self.z1 = 0.0;
        }
        if !self.z2.is_finite() || self.z2.abs() < 1e-30 {
            self.z2 = 0.0;
        }
        if y.is_finite() { y as f32 } else { 0.0 }
    }
}

/// Smooth soft-clipper: transparent up to 0.92, asymptotically capped at 0.992 (-0.07 dBFS).
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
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

/// Real-time 5.1 and 7.1 surround upmixer for in-place float32 buffers.
pub struct SurroundUpmixer {
    sample_rate: f32,
    /// 4th-order Linkwitz-Riley (24 dB/oct) LFE low-pass crossover (two cascaded 2nd-order Butterworth stages).
    lfe_lpf1: Biquad,
    lfe_lpf2: Biquad,
    surr_hpf_l: Biquad,
    surr_hpf_r: Biquad,
    /// Dual-stage all-pass phase decorrelators (distinct frequencies L vs R prevent mono collapse).
    ap_l1: Biquad,
    ap_l2: Biquad,
    ap_r1: Biquad,
    ap_r2: Biquad,
    /// Matching 4th-order Linkwitz-Riley (24 dB/oct) satellite HPFs for true bass management
    /// indexed for `[FL, FR, C, RL/BL, RR/BR, SL, SR]`.
    sat_hpfs1: [Biquad; 7],
    sat_hpfs2: [Biquad; 7],
    /// Asymmetric delay lines (`~11.5 ms` left, `~14.5 ms` right) for spacious rear decorrelation.
    delay_l: [f32; MAX_DELAY_SAMPLES],
    delay_r: [f32; MAX_DELAY_SAMPLES],
    delay_len_l: usize,
    delay_len_r: usize,
    delay_pos_l: usize,
    delay_pos_r: usize,
    aux_energy_env: f32,
    front_energy_env: f32,
    /// Hold timer in samples (~1.2 s max, draining 2x faster during active stereo and resetting
    /// immediately after ~150 ms of full silence on pause/stop).
    discrete_hold_samples: u32,
    silence_samples: u32,
    discrete_blend: f32,
    enabled_blend: f32,
    true_51_detected: bool,
}

impl SurroundUpmixer {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(8_000.0);
        let delay_len_l = ((sr * 0.0115).round() as usize).clamp(1, MAX_DELAY_SAMPLES);
        let delay_len_r = ((sr * 0.0145).round() as usize).clamp(1, MAX_DELAY_SAMPLES);
        Self {
            sample_rate: sr,
            lfe_lpf1: Biquad::lowpass(sr, 90.0),
            lfe_lpf2: Biquad::lowpass(sr, 90.0),
            surr_hpf_l: Biquad::highpass(sr, 120.0),
            surr_hpf_r: Biquad::highpass(sr, 120.0),
            ap_l1: Biquad::allpass(sr, 680.0, 0.70),
            ap_l2: Biquad::allpass(sr, 2400.0, 0.85),
            ap_r1: Biquad::allpass(sr, 1120.0, 0.70),
            ap_r2: Biquad::allpass(sr, 3650.0, 0.85),
            sat_hpfs1: std::array::from_fn(|_| Biquad::highpass(sr, 90.0)),
            sat_hpfs2: std::array::from_fn(|_| Biquad::highpass(sr, 90.0)),
            delay_l: [0.0; MAX_DELAY_SAMPLES],
            delay_r: [0.0; MAX_DELAY_SAMPLES],
            delay_len_l,
            delay_len_r,
            delay_pos_l: 0,
            delay_pos_r: 0,
            aux_energy_env: 0.0,
            front_energy_env: 0.0,
            discrete_hold_samples: 0,
            silence_samples: 0,
            discrete_blend: 0.0,
            enabled_blend: 1.0,
            true_51_detected: false,
        }
    }

    pub fn reconfigure(&mut self, sample_rate: f32) {
        let sr = sample_rate.max(8_000.0);
        self.sample_rate = sr;
        self.delay_len_l = ((sr * 0.0115).round() as usize).clamp(1, MAX_DELAY_SAMPLES);
        self.delay_len_r = ((sr * 0.0145).round() as usize).clamp(1, MAX_DELAY_SAMPLES);
        self.lfe_lpf1.set_lowpass(sr, 90.0);
        self.lfe_lpf2.set_lowpass(sr, 90.0);
        self.surr_hpf_l.set_highpass(sr, 120.0);
        self.surr_hpf_r.set_highpass(sr, 120.0);
        self.ap_l1.set_allpass(sr, 680.0, 0.70);
        self.ap_l2.set_allpass(sr, 2400.0, 0.85);
        self.ap_r1.set_allpass(sr, 1120.0, 0.70);
        self.ap_r2.set_allpass(sr, 3650.0, 0.85);
        for (h1, h2) in self.sat_hpfs1.iter_mut().zip(&mut self.sat_hpfs2) {
            h1.set_highpass(sr, 90.0);
            h2.set_highpass(sr, 90.0);
        }
        self.reset();
    }

    pub fn reset(&mut self) {
        self.lfe_lpf1.reset();
        self.lfe_lpf2.reset();
        self.surr_hpf_l.reset();
        self.surr_hpf_r.reset();
        self.ap_l1.reset();
        self.ap_l2.reset();
        self.ap_r1.reset();
        self.ap_r2.reset();
        for (h1, h2) in self.sat_hpfs1.iter_mut().zip(&mut self.sat_hpfs2) {
            h1.reset();
            h2.reset();
        }
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
        self.delay_pos_l = 0;
        self.delay_pos_r = 0;
        self.aux_energy_env = 0.0;
        self.front_energy_env = 0.0;
        self.discrete_hold_samples = 0;
        self.silence_samples = 0;
        self.discrete_blend = 0.0;
        self.true_51_detected = false;
    }

    pub fn sync_enabled_state(&mut self, enabled: bool) {
        self.enabled_blend = if enabled { 1.0 } else { 0.0 };
    }

    pub fn is_true_51_detected(&self) -> bool {
        self.true_51_detected
    }

    /// Processes a single multi-channel frame (`channels` must be `>= 6`, e.g. 6 for 5.1 or 8 for 7.1).
    #[inline]
    pub fn process_frame(&mut self, frame: &mut [f32], cfg: &DspSnapshot) {
        let ch_count = frame.len();
        if ch_count < 6 {
            return;
        }

        // Guard against corrupt NaN/Inf samples from hardware codecs waking from sleep/hibernate.
        let limit = ch_count.min(8);
        for s in &mut frame[..limit] {
            if !s.is_finite() {
                *s = 0.0;
            }
        }
        if !self.front_energy_env.is_finite() {
            self.front_energy_env = 0.0;
        }
        if !self.aux_energy_env.is_finite() {
            self.aux_energy_env = 0.0;
        }
        if !self.discrete_blend.is_finite() {
            self.discrete_blend = 0.0;
        }
        if !self.enabled_blend.is_finite() {
            self.enabled_blend = if cfg.enabled { 1.0 } else { 0.0 };
        }

        let crossover = cfg.lfe_crossover_hz;
        self.lfe_lpf1.set_lowpass(self.sample_rate, crossover);
        self.lfe_lpf2.set_lowpass(self.sample_rate, crossover);
        if cfg.bass_management {
            for (h1, h2) in self.sat_hpfs1.iter_mut().zip(&mut self.sat_hpfs2) {
                h1.set_highpass(self.sample_rate, crossover);
                h2.set_highpass(self.sample_rate, crossover);
            }
        }

        // Check auxiliary channels (C, LFE, RL/BL, RR/BR, and SL/SR on 7.1) for true discrete surround.
        let front_sq = 0.5 * (frame[0] * frame[0] + frame[1] * frame[1]);
        let front_coeff = if front_sq > self.front_energy_env {
            1.0 - (-1.0 / (self.sample_rate * 0.005)).exp()
        } else {
            1.0 - (-1.0 / (self.sample_rate * 0.015)).exp()
        };
        self.front_energy_env += front_coeff * (front_sq - self.front_energy_env);

        let aux_slice = &frame[2..ch_count.min(8)];
        let aux_sq = aux_slice.iter().map(|&s| s * s).sum::<f32>() / aux_slice.len() as f32;
        let env_coeff = if aux_sq > self.aux_energy_env {
            1.0 - (-1.0 / (self.sample_rate * 0.005)).exp()
        } else {
            1.0 - (-1.0 / (self.sample_rate * 0.015)).exp()
        };
        self.aux_energy_env += env_coeff * (aux_sq - self.aux_energy_env);

        if self.aux_energy_env > 1e-5 {
            // Discrete 5.1/7.1 signal present: lock immediately (~5 ms) and arm a 0.5 s hold.
            self.discrete_hold_samples = (self.sample_rate * 0.50) as u32;
            self.silence_samples = 0;
            self.true_51_detected = true;
        } else if self.front_energy_env < 1e-7 {
            // Full silence (paused/stopped video): release True 5.1 lock after ~100 ms.
            self.silence_samples = self.silence_samples.saturating_add(1);
            let silence_reset = (self.sample_rate * 0.10) as u32;
            if self.silence_samples >= silence_reset {
                self.discrete_hold_samples = 0;
                self.true_51_detected = false;
            } else if self.discrete_hold_samples > 0 {
                self.discrete_hold_samples -= 1;
                self.true_51_detected = true;
            } else {
                self.true_51_detected = false;
            }
        } else {
            // Active stereo on FL/FR with silent aux channels: drain hold 2x faster (~0.4 s total switch).
            self.silence_samples = 0;
            if self.discrete_hold_samples > 2 {
                self.discrete_hold_samples -= 2;
                self.true_51_detected = true;
            } else {
                self.discrete_hold_samples = 0;
                self.true_51_detected = false;
            }
        }

        let l = frame[0];
        let r = frame[1];
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r);
        let lfe = self.lfe_lpf2.process(self.lfe_lpf1.process(mid)) * cfg.lfe_gain;

        // Asymmetric delay lines + dual-stage all-pass decorrelation keep rear ambient image wide.
        let delayed_l = self.delay_l[self.delay_pos_l];
        let delayed_r = self.delay_r[self.delay_pos_r];
        self.delay_l[self.delay_pos_l] = side;
        self.delay_r[self.delay_pos_r] = -side;
        self.delay_pos_l += 1;
        if self.delay_pos_l >= self.delay_len_l {
            self.delay_pos_l = 0;
        }
        self.delay_pos_r += 1;
        if self.delay_pos_r >= self.delay_len_r {
            self.delay_pos_r = 0;
        }

        let decorr_l = self.ap_l2.process(self.ap_l1.process(self.surr_hpf_l.process(delayed_l)));
        let decorr_r = self.ap_r2.process(self.ap_r1.process(self.surr_hpf_r.process(delayed_r)));
        let matrix_rl = decorr_l * cfg.surround_gain;
        let matrix_rr = decorr_r * cfg.surround_gain;

        // Constant-power Mid/Side decoding for Surround Matrix:
        // `center_width = 0.0` focuses mid energy into Center; `1.0` keeps Front L/R wide.
        let width = cfg.center_width.clamp(0.0, 1.0);
        let center_steer = 1.0 - 0.65 * width;
        let front_mid_gain = (1.0 - center_steer * center_steer).max(0.0).sqrt();

        let (mut fl, mut fr, mut c, mut rl, mut rr, mut sl, mut sr_ch) = match cfg.mode {
            ModeCode::AllChannelStereo | ModeCode::Auto => (
                l,
                r,
                mid * cfg.center_gain,
                l * cfg.surround_gain,
                r * cfg.surround_gain,
                l * cfg.surround_gain,
                r * cfg.surround_gain,
            ),
            ModeCode::SurroundMatrix => (
                front_mid_gain * mid + side,
                front_mid_gain * mid - side,
                mid * center_steer * cfg.center_gain,
                matrix_rl,
                matrix_rr,
                // On 7.1 setups, side speakers receive a slightly gentler ambient blend than back speakers.
                (0.75 * matrix_rl + 0.25 * l * cfg.surround_gain),
                (0.75 * matrix_rr + 0.25 * r * cfg.surround_gain),
            ),
        };

        // Optional true bass management: 4th-order Linkwitz-Riley (24 dB/oct) HPF on all satellites.
        if cfg.bass_management {
            fl = self.sat_hpfs2[0].process(self.sat_hpfs1[0].process(fl));
            fr = self.sat_hpfs2[1].process(self.sat_hpfs1[1].process(fr));
            c = self.sat_hpfs2[2].process(self.sat_hpfs1[2].process(c));
            rl = self.sat_hpfs2[3].process(self.sat_hpfs1[3].process(rl));
            rr = self.sat_hpfs2[4].process(self.sat_hpfs1[4].process(rr));
            if ch_count >= 8 {
                sl = self.sat_hpfs2[5].process(self.sat_hpfs1[5].process(sl));
                sr_ch = self.sat_hpfs2[6].process(self.sat_hpfs1[6].process(sr_ch));
            }
        }

        // Smooth 20 ms click-free crossfades.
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

        let wet = self.enabled_blend * (1.0 - self.discrete_blend);
        if wet <= 0.0 {
            return;
        }
        let dry = 1.0 - wet;

        let upmixed = [fl, fr, c, lfe, rl, rr, sl, sr_ch];
        let limit = ch_count.min(8);
        for i in 0..limit {
            frame[i] = soft_clip(frame[i] * dry + upmixed[i] * wet);
        }
    }

    /// Processes an interleaved float32 buffer of `frame_count` frames.
    /// Gracefully bypasses endpoints with fewer than 6 channels (e.g., stereo headphones).
    pub fn process_buffer(&mut self, buf: &mut [f32], channels: usize, cfg: &DspSnapshot) {
        if channels < 6 {
            return;
        }
        for chunk in buf.chunks_exact_mut(channels) {
            self.process_frame(chunk, cfg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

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
    fn seven_point_one_populates_all_8_speakers() {
        let mut up = SurroundUpmixer::new(48_000.0);
        let cfg = DspSnapshot::default();
        let mut frame = [0.5, -0.3, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        up.process_frame(&mut frame, &cfg);
        assert!((frame[4] - 0.5).abs() < 1e-5, "BL should mirror FL");
        assert!((frame[5] + 0.3).abs() < 1e-5, "BR should mirror FR");
        assert!((frame[6] - 0.5).abs() < 1e-5, "SL should mirror FL");
        assert!((frame[7] + 0.3).abs() < 1e-5, "SR should mirror FR");
    }

    #[test]
    fn stereo_endpoints_bypass_cleanly() {
        let mut up = SurroundUpmixer::new(48_000.0);
        let cfg = DspSnapshot::default();
        let mut buf = [0.4, -0.7, 0.2, 0.1];
        up.process_buffer(&mut buf, 2, &cfg);
        assert_eq!(buf, [0.4, -0.7, 0.2, 0.1]);
    }

    #[test]
    fn matrix_center_width_conserves_front_center_energy() {
        let cfg_narrow = DspSnapshot {
            mode: ModeCode::SurroundMatrix,
            center_gain: 1.0,
            center_width: 0.0,
            ..Default::default()
        };
        let cfg_wide = DspSnapshot {
            mode: ModeCode::SurroundMatrix,
            center_gain: 1.0,
            center_width: 1.0,
            ..Default::default()
        };
        let mut up1 = SurroundUpmixer::new(48_000.0);
        let mut up2 = SurroundUpmixer::new(48_000.0);
        let mut f_narrow = [0.5, 0.5, 0.0, 0.0, 0.0, 0.0];
        let mut f_wide = [0.5, 0.5, 0.0, 0.0, 0.0, 0.0];
        up1.process_frame(&mut f_narrow, &cfg_narrow);
        up2.process_frame(&mut f_wide, &cfg_wide);
        assert!(f_narrow[2] > f_wide[2], "narrow width should send more mid energy to Center");
        assert!(f_wide[0] > f_narrow[0], "wide width should keep more mid energy in Front L/R");
    }

    #[test]
    fn rear_decorrelation_breaks_strict_antiphase_symmetry() {
        let sr = 48_000.0f32;
        let cfg = DspSnapshot {
            mode: ModeCode::SurroundMatrix,
            ..Default::default()
        };
        let mut up = SurroundUpmixer::new(sr);
        let mut sum_abs_sum = 0.0f32;
        for n in 0..3000 {
            let s = (2.0 * PI * 900.0 * n as f32 / sr).sin() * 0.5;
            let mut f = [s, -s, 0.0, 0.0, 0.0, 0.0];
            up.process_frame(&mut f, &cfg);
            if n > 1200 {
                // Without decorrelation, RL == -RR so (RL + RR) would be 0.
                sum_abs_sum += (f[4] + f[5]).abs();
            }
        }
        assert!(sum_abs_sum > 20.0, "Rear L/R should be phase-decorrelated (got {sum_abs_sum})");
    }

    #[test]
    fn bass_management_highpasses_satellites_at_crossover() {
        let sr = 48_000.0f32;
        let cfg = DspSnapshot {
            bass_management: true,
            lfe_crossover_hz: 100.0,
            ..Default::default()
        };
        let measure_fl = |hz: f32| -> f32 {
            let mut up = SurroundUpmixer::new(sr);
            let mut sum = 0.0f32;
            for n in 0..4800 {
                let s = (2.0 * PI * hz * n as f32 / sr).sin() * 0.5;
                let mut f = [s, s, 0.0, 0.0, 0.0, 0.0];
                up.process_frame(&mut f, &cfg);
                if n >= 1200 {
                    sum += f[0] * f[0];
                }
            }
            (sum / 3600.0).sqrt()
        };
        let low = measure_fl(30.0);
        let high = measure_fl(1_000.0);
        assert!(low < 0.05, "30 Hz should be attenuated on satellites (got {low})");
        assert!(high > 0.33, "1 kHz should pass cleanly on satellites (got {high})");
    }

    #[test]
    fn auto_mode_preserves_discrete_51_and_switches_fast_to_stereo() {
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

        // Brief 200 ms stereo-only gap inside a 5.1 track stays locked (no flicker).
        for _ in 0..9_600 {
            let mut gap = [0.2, -0.2, 0.0, 0.0, 0.0, 0.0];
            up.process_frame(&mut gap, &cfg);
        }
        assert!(up.is_true_51_detected(), "Short 200 ms gap must not flicker");

        // Sustained stereo music (~0.5 s) switches cleanly back to All-Channel Stereo.
        for _ in 0..24_000 {
            let mut stereo = [0.3, -0.3, 0.0, 0.0, 0.0, 0.0];
            up.process_frame(&mut stereo, &cfg);
        }
        assert!(
            !up.is_true_51_detected(),
            "Active stereo playback should switch back to All-Channel Stereo within ~0.4 s"
        );

        // Re-lock into True 5.1, then pause/stop (~300 ms silence) -> fast reset.
        for _ in 0..2000 {
            let mut d = discrete;
            up.process_frame(&mut d, &cfg);
        }
        assert!(up.is_true_51_detected());
        for _ in 0..15_000 {
            let mut silent = [0.0; 6];
            up.process_frame(&mut silent, &cfg);
        }
        assert!(
            !up.is_true_51_detected(),
            "Stopping/pausing True 5.1 audio should reset lock quickly"
        );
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
    fn crossover_and_bass_management_work_accurately_at_192khz() {
        let sr = 192_000.0f32;
        let measure_at = |tone_hz: f32, xover_hz: f32, bm: bool, ch: usize| -> f32 {
            let mut up = SurroundUpmixer::new(sr);
            let cfg = DspSnapshot {
                lfe_crossover_hz: xover_hz,
                bass_management: bm,
                ..Default::default()
            };
            let total = 38_400usize; // 200 ms at 192 kHz
            let settle = 19_200usize;
            let mut sum = 0.0f32;
            for n in 0..total {
                let s = (2.0 * PI * tone_hz * n as f32 / sr).sin() * 0.5;
                let mut f = [s, s, 0.0, 0.0, 0.0, 0.0];
                up.process_frame(&mut f, &cfg);
                if n >= settle {
                    sum += f[ch] * f[ch];
                }
            }
            (sum / (total - settle) as f32).sqrt()
        };

        // 1) LFE crossover shift at 192 kHz: 110 Hz tone is loud at 180 Hz crossover, attenuated at 50 Hz.
        let lfe_high_xover = measure_at(110.0, 180.0, false, 3);
        let lfe_low_xover = measure_at(110.0, 50.0, false, 3);
        assert!(
            lfe_high_xover > 0.25 && lfe_low_xover < 0.04,
            "192 kHz LFE crossover broken: high={lfe_high_xover}, low={lfe_low_xover}"
        );

        // 2) Satellite HPF bass management at 192 kHz: 45 Hz strongly attenuated on FL, 1 kHz unity.
        let sat_low = measure_at(45.0, 140.0, true, 0);
        let sat_high = measure_at(1_000.0, 140.0, true, 0);
        assert!(
            sat_low < 0.03 && sat_high > 0.33,
            "192 kHz satellite HPF broken: low={sat_low}, high={sat_high}"
        );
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

    #[test]
    fn recovers_cleanly_from_nan_and_inf_wake_samples() {
        let mut up = SurroundUpmixer::new(192_000.0);
        let cfg = DspSnapshot {
            mode: ModeCode::Auto,
            bass_management: true,
            ..Default::default()
        };
        let mut bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 0.0, 0.0];
        up.process_frame(&mut bad, &cfg);
        assert!(bad.iter().all(|s| s.is_finite()));

        // Subsequent normal 500 Hz stereo frames must upmix cleanly with zero NaN poisoning.
        let sr = 192_000.0f32;
        let mut max_rl = 0.0f32;
        let mut max_rr = 0.0f32;
        for n in 0..2000 {
            let s = (2.0 * PI * 500.0 * n as f32 / sr).sin() * 0.5;
            let mut good = [s, -s * 0.8, 0.0, 0.0, 0.0, 0.0];
            up.process_frame(&mut good, &cfg);
            assert!(good.iter().all(|v| v.is_finite()));
            if n >= 500 {
                max_rl = max_rl.max(good[4].abs());
                max_rr = max_rr.max(good[5].abs());
            }
        }
        assert!(max_rl > 0.35, "RL should recover after NaN wake glitch (got {max_rl})");
        assert!(max_rr > 0.25, "RR should recover after NaN wake glitch (got {max_rr})");
    }
}
