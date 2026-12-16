//! OTT-style multiband upward + downward compressor.
//!
//! The signal is split into three bands (Low, Mid, High) by phase-coherent Linkwitz–Riley
//! 4th-order crossovers (88.3 Hz and 2500 Hz) with all-pass phase compensation, so with the
//! compressors idle the bands sum to a flat magnitude. Each band then runs a downward compressor
//! above `Above Threshold` and an upward compressor below `Below Threshold` at the same time, both
//! with a 6 dB soft knee; the upward gain is capped at +30 dB so digital silence is not amplified
//! without bound. Depth blends the (input-gained) dry signal with the compressed bands, and Output
//! Gain trims the result.

use super::dynamics::compressor_curve;
use super::util::coef;
use crate::biquad::{Biquad, Coeffs, FilterType};
use crate::{AudioEffect, ParamSpec, ParamValues, Smoothed, Unit, block_len, db_to_gain, param_plumbing};

/// Number of bands (Low, Mid, High).
const BANDS: usize = 3;
/// Channels handled per sample with per-channel crossover state.
const MAX_CH: usize = 8;
/// Low/Mid crossover (Hz).
const XO_LOW_MID: f64 = 88.3;
/// Mid/High crossover (Hz).
const XO_MID_HIGH: f64 = 2500.0;
/// Soft-knee width of both compressors (dB).
const KNEE: f32 = 6.0;
/// Most upward gain (dB).
const UP_MAX_DB: f32 = 30.0;
/// RMS detector window (ms).
const RMS_MS: f32 = 10.0;

/// Per-band voicing: above threshold, downward ratio, below threshold, upward ratio, attack (ms),
/// release (ms), band out gain (dB). Indexed Low, Mid, High.
const BAND_SETUP: [[f32; 7]; BANDS] =
    [[-33.8, 66.7, -40.8, 4.17, 47.8, 282.0, 5.2], [-30.2, 66.7, -41.8, 4.17, 22.4, 282.0, 5.7], [-35.5, 66.7, -40.8, 4.17, 13.5, 282.0, 10.3]];

/// User gain parameter id of band `b`.
const BAND_GAIN_IDS: [&str; BANDS] = ["low_gain", "mid_gain", "high_gain"];

/// Downward compression gain (dB, ≤ 0) for a detector level, 6 dB soft knee.
#[inline]
fn down_gain(level: f32, threshold: f32, ratio: f32) -> f32 {
    compressor_curve(level, threshold, ratio, KNEE) - level
}

/// Upward compression gain (dB, ≥ 0) for a detector level below `threshold`, 6 dB soft knee, capped
/// at [`UP_MAX_DB`]. The mirror image of [`down_gain`] about the threshold.
#[inline]
fn up_gain(level: f32, threshold: f32, ratio: f32) -> f32 {
    let d = threshold - level; // > 0 below the threshold
    let g = if 2.0 * d.abs() <= KNEE {
        (1.0 - 1.0 / ratio) * (d + KNEE * 0.5).powi(2) / (2.0 * KNEE)
    } else if d > 0.0 {
        (1.0 - 1.0 / ratio) * d
    } else {
        0.0
    };
    g.min(UP_MAX_DB)
}

/// Per-channel crossover state: LR4 split at 88.3 Hz then 2500 Hz, with a 2nd-order all-pass on the
/// low band at the upper crossover so the three bands sum to an all-pass (flat magnitude).
#[derive(Clone, Copy, Debug)]
struct XoState {
    lp1: [Biquad; 2],
    hp1: [Biquad; 2],
    lp2: [Biquad; 2],
    hp2: [Biquad; 2],
    ap2: Biquad,
}

impl Default for XoState {
    fn default() -> Self {
        XoState { lp1: [Biquad::new(); 2], hp1: [Biquad::new(); 2], lp2: [Biquad::new(); 2], hp2: [Biquad::new(); 2], ap2: Biquad::new() }
    }
}

/// Crossover coefficients (fixed; they do not depend on any user parameter).
#[derive(Clone, Copy, Debug)]
struct XoCoeffs {
    lp1: Coeffs,
    hp1: Coeffs,
    lp2: Coeffs,
    hp2: Coeffs,
    ap2: Coeffs,
}

impl Default for XoCoeffs {
    fn default() -> Self {
        XoCoeffs { lp1: Coeffs::IDENTITY, hp1: Coeffs::IDENTITY, lp2: Coeffs::IDENTITY, hp2: Coeffs::IDENTITY, ap2: Coeffs::IDENTITY }
    }
}

/// Split one input sample into `[Low, Mid, High]`, advancing the per-channel filter state.
#[inline]
fn split(st: &mut XoState, c: &XoCoeffs, x: f64) -> [f64; BANDS] {
    let lr = |f: &mut [Biquad; 2], co: &Coeffs, v: f64| {
        let u = f[0].tick(co, v);
        f[1].tick(co, u)
    };
    let low = lr(&mut st.lp1, &c.lp1, x);
    let rest = lr(&mut st.hp1, &c.hp1, x);
    let low = st.ap2.tick(&c.ap2, low);
    let mid = lr(&mut st.lp2, &c.lp2, rest);
    let high = lr(&mut st.hp2, &c.hp2, rest);
    [low, mid, high]
}

/// Three-band OTT compressor: LR4 crossovers, a downward and an upward compressor per band, Depth
/// (dry/wet), Input and Output gain and per-band output-gain offsets.
pub struct OttCompressor {
    pv: ParamValues,
    sr: f32,
    xc: XoCoeffs,
    state: Vec<XoState>,
    /// Per-band RMS mean-square detector (linked across channels).
    ms: [f32; BANDS],
    /// Per-band smoothed gain (dB; negative for downward, positive for upward).
    env: [f32; BANDS],
    att: [f32; BANDS],
    rel: [f32; BANDS],
    rms_c: f32,
    in_gain: Smoothed,
    out_gain: Smoothed,
    depth: Smoothed,
    band_gain: [Smoothed; BANDS],
}

impl OttCompressor {
    pub const PARAMS: &'static [ParamSpec] = &[
        ParamSpec::new("depth", "Depth", 0.0, 100.0, 100.0, Unit::Percent),
        ParamSpec::log("time", "Time", 10.0, 1000.0, 100.0, Unit::Percent),
        ParamSpec::new("in_gain", "In Gain", -24.0, 24.0, 0.0, Unit::Decibels),
        ParamSpec::new("out_gain", "Out Gain", -24.0, 24.0, 0.0, Unit::Decibels),
        ParamSpec::new("up_strength", "Upward Strength", 0.0, 200.0, 100.0, Unit::Percent),
        ParamSpec::new("down_strength", "Downward Strength", 0.0, 200.0, 100.0, Unit::Percent),
        ParamSpec::new("low_gain", "Low Gain", -24.0, 24.0, 0.0, Unit::Decibels),
        ParamSpec::new("mid_gain", "Mid Gain", -24.0, 24.0, 0.0, Unit::Decibels),
        ParamSpec::new("high_gain", "High Gain", -24.0, 24.0, 0.0, Unit::Decibels),
    ];

    pub fn new(sample_rate: f32, channels: usize) -> Self {
        let mut s = OttCompressor {
            pv: ParamValues::new(Self::PARAMS),
            sr: sample_rate,
            xc: XoCoeffs::default(),
            state: vec![XoState::default(); channels.max(1)],
            ms: [0.0; BANDS],
            env: [0.0; BANDS],
            att: [0.0; BANDS],
            rel: [0.0; BANDS],
            rms_c: coef(RMS_MS, sample_rate),
            in_gain: Smoothed::with_ms(1.0, sample_rate, 20.0),
            out_gain: Smoothed::with_ms(1.0, sample_rate, 20.0),
            depth: Smoothed::with_ms(1.0, sample_rate, 20.0),
            band_gain: [Smoothed::with_ms(1.0, sample_rate, 20.0); BANDS],
        };
        s.apply_params(true);
        s
    }

    fn apply_params(&mut self, snap: bool) {
        let sr = self.sr as f64;
        let q = std::f64::consts::FRAC_1_SQRT_2;
        self.xc = XoCoeffs {
            lp1: Coeffs::design(FilterType::LowPass, sr, XO_LOW_MID, q, 0.0),
            hp1: Coeffs::design(FilterType::HighPass, sr, XO_LOW_MID, q, 0.0),
            lp2: Coeffs::design(FilterType::LowPass, sr, XO_MID_HIGH, q, 0.0),
            hp2: Coeffs::design(FilterType::HighPass, sr, XO_MID_HIGH, q, 0.0),
            ap2: Coeffs::design(FilterType::AllPass, sr, XO_MID_HIGH, q, 0.0),
        };
        let time = self.pv.v("time") / 100.0;
        for b in 0..BANDS {
            self.att[b] = coef(BAND_SETUP[b][4] * time, self.sr);
            self.rel[b] = coef(BAND_SETUP[b][5] * time, self.sr);
            self.band_gain[b].set(db_to_gain(BAND_SETUP[b][6] + self.pv.v(BAND_GAIN_IDS[b])));
        }
        self.in_gain.set(db_to_gain(self.pv.v("in_gain")));
        self.out_gain.set(db_to_gain(self.pv.v("out_gain")));
        self.depth.set(self.pv.v("depth") / 100.0);
        if snap {
            self.in_gain.snap();
            self.out_gain.snap();
            self.depth.snap();
            self.band_gain.iter_mut().for_each(Smoothed::snap);
        }
    }
}

impl AudioEffect for OttCompressor {
    param_plumbing!("ott_compressor");
    fn transfer_db(&self, band: usize, input_db: f32) -> Option<f32> {
        if band >= BANDS {
            return None;
        }
        let down = self.pv.v("down_strength") / 100.0;
        let up = self.pv.v("up_strength") / 100.0;
        let g = down_gain(input_db, BAND_SETUP[band][0], BAND_SETUP[band][1]) * down
            + up_gain(input_db, BAND_SETUP[band][2], BAND_SETUP[band][3]) * up
            + BAND_SETUP[band][6]
            + self.pv.v(BAND_GAIN_IDS[band]);
        Some(input_db + g)
    }
    fn reset(&mut self) {
        self.state.iter_mut().for_each(|s| *s = XoState::default());
        self.ms = [0.0; BANDS];
        self.env = [0.0; BANDS];
        self.in_gain.snap();
        self.out_gain.snap();
        self.depth.snap();
        self.band_gain.iter_mut().for_each(Smoothed::snap);
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let n = block_len(channels);
        let nch = channels.len().min(self.state.len()).min(MAX_CH);
        if nch == 0 {
            return;
        }
        let down_strength = self.pv.v("down_strength") / 100.0;
        let up_strength = self.pv.v("up_strength") / 100.0;
        for i in 0..n {
            let (ig, og, depth) = (self.in_gain.tick(), self.out_gain.tick(), self.depth.tick());
            let mut bg = [0.0f32; BANDS];
            for (b, g) in bg.iter_mut().enumerate() {
                *g = self.band_gain[b].tick();
            }
            // Split every channel, and take the loudest channel's power for the linked detector.
            let mut dry = [0.0f32; MAX_CH];
            let mut bands = [[0.0f32; BANDS]; MAX_CH];
            let mut ms_in = [0.0f32; BANDS];
            for ch in 0..nch {
                let x = channels[ch][i] * ig;
                dry[ch] = x;
                let s = split(&mut self.state[ch], &self.xc, x as f64);
                for b in 0..BANDS {
                    bands[ch][b] = s[b] as f32;
                    ms_in[b] = ms_in[b].max(bands[ch][b] * bands[ch][b]);
                }
            }
            // Per-band gain computer: downward above + upward below, one attack/release envelope.
            let mut gains = [0.0f32; BANDS];
            for b in 0..BANDS {
                self.ms[b] = self.rms_c * self.ms[b] + (1.0 - self.rms_c) * ms_in[b];
                if !(1e-30..=f32::MAX).contains(&self.ms[b]) {
                    self.ms[b] = 0.0;
                }
                let level = 10.0 * self.ms[b].max(1e-20).log10();
                let target =
                    down_gain(level, BAND_SETUP[b][0], BAND_SETUP[b][1]) * down_strength + up_gain(level, BAND_SETUP[b][2], BAND_SETUP[b][3]) * up_strength;
                let c = if target < self.env[b] { self.att[b] } else { self.rel[b] };
                self.env[b] = c * self.env[b] + (1.0 - c) * target;
                if !(1e-7..=f32::MAX).contains(&self.env[b].abs()) {
                    self.env[b] = 0.0;
                }
                gains[b] = db_to_gain(self.env[b]) * bg[b];
            }
            for ch in 0..nch {
                let mut wet = 0.0f32;
                for b in 0..BANDS {
                    wet += bands[ch][b] * gains[b];
                }
                let d = dry[ch];
                channels[ch][i] = (d + depth * (wet - d)) * og;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    const SR: f32 = 48000.0;

    fn xo(sr: f64) -> (XoCoeffs, XoState) {
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let c = XoCoeffs {
            lp1: Coeffs::design(FilterType::LowPass, sr, XO_LOW_MID, q, 0.0),
            hp1: Coeffs::design(FilterType::HighPass, sr, XO_LOW_MID, q, 0.0),
            lp2: Coeffs::design(FilterType::LowPass, sr, XO_MID_HIGH, q, 0.0),
            hp2: Coeffs::design(FilterType::HighPass, sr, XO_MID_HIGH, q, 0.0),
            ap2: Coeffs::design(FilterType::AllPass, sr, XO_MID_HIGH, q, 0.0),
        };
        (c, XoState::default())
    }

    #[test]
    fn crossovers_sum_to_a_flat_magnitude() {
        let (c, mut st) = xo(SR as f64);
        for freq in [30.0, 88.3, 300.0, 2500.0, 8000.0, 15000.0] {
            let x = sine(freq, 0.5, SR as f64, SR as usize, 0.0);
            let mut sum = Vec::with_capacity(x.len());
            for &v in &x {
                let b = split(&mut st, &c, v as f64);
                sum.push((b[0] + b[1] + b[2]) as f32);
            }
            // Steady state only (the low crossover settles slowly at 30 Hz).
            let n = x.len();
            let g = db(rms(&sum[n / 2..]) / rms(&x[n / 2..]));
            assert!(g.abs() < 0.2, "bands sum not flat at {freq} Hz: {g} dB");
        }
    }

    #[test]
    fn downward_and_upward_curves_are_continuous_and_bounded() {
        let (t, r) = (-30.0f32, 4.0f32);
        // Downward: 0 well below, negative above, and continuous through the knee.
        assert!(down_gain(-60.0, t, r).abs() < 1e-6);
        assert!(down_gain(0.0, t, r) < -20.0);
        assert!((down_gain(t + KNEE / 2.0, t, r) - (1.0 / r - 1.0) * KNEE / 2.0).abs() < 1e-5);
        // Upward: 0 well above, positive below, capped at +30 dB, continuous through the knee.
        assert!(up_gain(0.0, t, r).abs() < 1e-6);
        assert!(up_gain(t - KNEE / 2.0, t, r) > 0.0);
        assert!((up_gain(t - KNEE / 2.0, t, r) - (1.0 - 1.0 / r) * KNEE / 2.0).abs() < 1e-5);
        assert_eq!(up_gain(-200.0, t, r), UP_MAX_DB, "silence is capped");
        // Both gains fall as the level rises (more downward cut, less upward boost).
        let mut prev = f32::MAX;
        for k in 0..400 {
            let y = down_gain(-80.0 + k as f32 * 0.2, t, r);
            assert!(y <= prev, "downward gain not monotonic");
            prev = y;
        }
        let mut prev = f32::MAX;
        for k in 0..400 {
            let y = up_gain(-80.0 + k as f32 * 0.2, t, r);
            assert!(y <= prev, "upward gain not monotonic");
            prev = y;
        }
    }
}
