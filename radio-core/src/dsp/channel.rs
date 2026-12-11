//! Complex channel filter (Weaver method)
//!
//! Selects one band of a complex (I/Q) signal: the band is shifted down to
//! 0 Hz, both rails are lowpass filtered with the same 8th-order
//! Butterworth, and the result is shifted back up. Unlike a real bandpass
//! this treats positive and negative frequencies separately, so one filter
//! does sideband selection for SSB and CW (a passband on one side of the
//! carrier), the symmetric channel filter for AM and FM (a passband around
//! the carrier) and, fed a real signal, single-sideband generation.

use super::filter_design::{Biquad, BiquadCoeffs};
use super::modulation::IqSample;
#[cfg(not(feature = "std"))]
use crate::math::F32Ext;

/// Second-order sections per rail (8th order).
const SECTIONS: usize = 4;

/// Q of each section of an 8th-order Butterworth lowpass.
const BUTTERWORTH_Q: [f32; SECTIONS] = [0.509_80, 0.601_34, 0.899_98, 2.562_92];

/// Samples between renormalisations of the recursive oscillator.
const RENORM_INTERVAL: u16 = 256;

/// A band of the complex spectrum, in Hz relative to the carrier.
///
/// `low_hz < high_hz`; both may be negative (the lower sideband).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Passband {
    /// Lower edge in Hz.
    pub low_hz: f32,
    /// Upper edge in Hz.
    pub high_hz: f32,
}

impl Passband {
    /// A passband from `low_hz` to `high_hz` (swapped if given reversed).
    #[must_use]
    pub fn new(low_hz: f32, high_hz: f32) -> Self {
        if low_hz <= high_hz {
            Self { low_hz, high_hz }
        } else {
            Self {
                low_hz: high_hz,
                high_hz: low_hz,
            }
        }
    }

    /// Centre frequency in Hz.
    #[must_use]
    pub fn center_hz(&self) -> f32 {
        0.5 * (self.low_hz + self.high_hz)
    }

    /// Width in Hz.
    #[must_use]
    pub fn width_hz(&self) -> f32 {
        self.high_hz - self.low_hz
    }

    /// The same band on the other side of the carrier.
    #[must_use]
    pub fn mirrored(&self) -> Self {
        Self {
            low_hz: -self.high_hz,
            high_hz: -self.low_hz,
        }
    }
}

/// Complex bandpass filter with an arbitrary passband.
#[derive(Clone, Debug)]
pub struct ChannelFilter {
    sample_rate: f32,
    passband: Passband,
    /// Oscillator phasor at the passband centre.
    osc: IqSample,
    /// Per-sample rotation of the phasor.
    step: IqSample,
    renorm: u16,
    i_rail: [Biquad; SECTIONS],
    q_rail: [Biquad; SECTIONS],
}

impl ChannelFilter {
    /// A filter for `passband` at `sample_rate` Hz.
    #[must_use]
    pub fn new(sample_rate: f32, passband: Passband) -> Self {
        let mut filter = Self {
            sample_rate,
            passband,
            osc: IqSample::new(1.0, 0.0),
            step: IqSample::new(1.0, 0.0),
            renorm: 0,
            i_rail: [Biquad::default(); SECTIONS],
            q_rail: [Biquad::default(); SECTIONS],
        };
        filter.set_passband(passband);
        filter
    }

    /// Moves the passband. Edges are limited to ±45 % of the sample rate
    /// and the width to at least 20 Hz; the filter state is kept, so
    /// retuning does not click more than the change itself.
    pub fn set_passband(&mut self, passband: Passband) {
        let limit = 0.45 * self.sample_rate;
        let low = passband.low_hz.clamp(-limit, limit);
        let high = passband.high_hz.clamp(-limit, limit);
        let center = 0.5 * (low + high);
        let half_width = (0.5 * (high - low)).clamp(10.0, limit);
        self.passband = Passband::new(center - half_width, center + half_width);

        let angle = 2.0 * core::f32::consts::PI * center / self.sample_rate;
        self.step = IqSample::new(angle.cos(), angle.sin());
        for (section, q) in BUTTERWORTH_Q.iter().enumerate() {
            let coeffs = BiquadCoeffs::lowpass(half_width, self.sample_rate, *q);
            self.i_rail[section].set_coeffs(coeffs);
            self.q_rail[section].set_coeffs(coeffs);
        }
    }

    /// The passband in effect (after limiting).
    #[must_use]
    pub fn passband(&self) -> Passband {
        self.passband
    }

    /// Filters one sample; the output is at the input's frequencies.
    pub fn process(&mut self, input: IqSample) -> IqSample {
        let baseband = self.process_to_baseband(input);
        let osc = self.advance();
        baseband.multiply(osc)
    }

    /// Filters one sample and leaves the passband centred on 0 Hz (the
    /// first two Weaver steps). [`ChannelFilter::process`] is this followed
    /// by the shift back up.
    fn process_to_baseband(&mut self, input: IqSample) -> IqSample {
        let shifted = input.multiply(self.osc.conjugate());
        let mut i = shifted.i;
        let mut q = shifted.q;
        for section in 0..SECTIONS {
            i = self.i_rail[section].process(i);
            q = self.q_rail[section].process(q);
        }
        IqSample::new(i, q)
    }

    /// Returns the current phasor and steps the oscillator.
    fn advance(&mut self) -> IqSample {
        let current = self.osc;
        self.osc = self.osc.multiply(self.step);
        self.renorm += 1;
        if self.renorm >= RENORM_INTERVAL {
            self.renorm = 0;
            // One Newton step towards unit magnitude: no square root.
            let mag_sq = self.osc.i * self.osc.i + self.osc.q * self.osc.q;
            self.osc = self.osc.scale(1.5 - 0.5 * mag_sq);
        }
        current
    }

    /// Clears the filter state and the oscillator phase.
    pub fn reset(&mut self) {
        self.osc = IqSample::new(1.0, 0.0);
        self.renorm = 0;
        for section in 0..SECTIONS {
            self.i_rail[section].reset();
            self.q_rail[section].reset();
        }
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    const FS: f32 = 48_000.0;

    /// RMS magnitude of the filter's steady-state response to a complex
    /// tone at `freq_hz` (negative: below the carrier).
    fn response(filter: &mut ChannelFilter, freq_hz: f32) -> f32 {
        filter.reset();
        let n = 9600;
        let mut acc = 0.0f64;
        for k in 0..n {
            let phase = 2.0 * core::f32::consts::PI * freq_hz * k as f32 / FS;
            let out = filter.process(IqSample::new(phase.cos(), phase.sin()));
            if k >= n / 2 {
                acc += f64::from(out.i * out.i + out.q * out.q);
            }
        }
        (acc / f64::from(n / 2)).sqrt() as f32
    }

    fn db(x: f32) -> f32 {
        20.0 * x.max(1e-9).log10()
    }

    #[test]
    fn passband_helpers() {
        let p = Passband::new(2900.0, 200.0);
        assert_eq!((p.low_hz, p.high_hz), (200.0, 2900.0));
        assert_eq!(p.center_hz(), 1550.0);
        assert_eq!(p.width_hz(), 2700.0);
        assert_eq!(p.mirrored(), Passband::new(-2900.0, -200.0));
    }

    #[test]
    fn passes_the_band_within_1_db() {
        let mut f = ChannelFilter::new(FS, Passband::new(200.0, 2900.0));
        for freq in [400.0, 1000.0, 1550.0, 2000.0, 2700.0] {
            let g = db(response(&mut f, freq));
            assert!(g.abs() < 1.0, "{freq} Hz: {g} dB");
        }
    }

    #[test]
    fn rejects_the_opposite_sideband_by_40_db() {
        let mut f = ChannelFilter::new(FS, Passband::new(200.0, 2900.0));
        // 600 Hz past the passband edge the 8th-order skirt is at -25 dB.
        assert!(db(response(&mut f, -400.0)) < -20.0);
        for freq in [-1000.0, -2000.0, -2700.0] {
            let g = db(response(&mut f, freq));
            assert!(g < -40.0, "{freq} Hz: {g} dB");
        }
    }

    #[test]
    fn rejects_out_of_band_on_the_same_side() {
        let mut f = ChannelFilter::new(FS, Passband::new(200.0, 2900.0));
        assert!(db(response(&mut f, 5000.0)) < -40.0);
        assert!(db(response(&mut f, 8000.0)) < -60.0);
    }

    #[test]
    fn mirrored_passband_selects_the_lower_sideband() {
        let mut f = ChannelFilter::new(FS, Passband::new(200.0, 2900.0).mirrored());
        assert!(db(response(&mut f, -1000.0)).abs() < 1.0);
        assert!(db(response(&mut f, 1000.0)) < -40.0);
    }

    #[test]
    fn narrow_cw_passband_is_selective() {
        let mut f = ChannelFilter::new(FS, Passband::new(600.0, 800.0));
        assert!(db(response(&mut f, 700.0)).abs() < 1.0);
        assert!(db(response(&mut f, 1000.0)) < -40.0);
        assert!(db(response(&mut f, 400.0)) < -40.0);
    }

    #[test]
    fn symmetric_passband_keeps_both_sidebands() {
        let mut f = ChannelFilter::new(FS, Passband::new(-3000.0, 3000.0));
        assert!(db(response(&mut f, 1000.0)).abs() < 1.0);
        assert!(db(response(&mut f, -1000.0)).abs() < 1.0);
        assert!(db(response(&mut f, 9000.0)) < -60.0);
    }

    #[test]
    fn edges_are_limited_to_the_sample_rate() {
        let mut f = ChannelFilter::new(8000.0, Passband::new(-6000.0, 6000.0));
        let p = f.passband();
        assert!(p.high_hz <= 0.45 * 8000.0 + 1.0 && p.low_hz >= -0.45 * 8000.0 - 1.0);
        f.set_passband(Passband::new(700.0, 700.0));
        assert!(f.passband().width_hz() >= 20.0);
    }

    #[test]
    fn oscillator_stays_normalised_over_a_long_run() {
        let mut f = ChannelFilter::new(FS, Passband::new(200.0, 2900.0));
        let mut last = IqSample::default();
        for k in 0..200_000 {
            let phase = 2.0 * core::f32::consts::PI * 1000.0 * k as f32 / FS;
            last = f.process(IqSample::new(phase.cos(), phase.sin()));
        }
        assert!(
            (last.magnitude() - 1.0).abs() < 0.05,
            "{}",
            last.magnitude()
        );
    }

    #[test]
    fn a_real_input_becomes_single_sideband() {
        // Fed a real tone (both sidebands), only the selected one remains:
        // the output is a constant-magnitude complex tone.
        let mut f = ChannelFilter::new(FS, Passband::new(200.0, 2900.0));
        let (mut min, mut max) = (f32::MAX, 0.0f32);
        for k in 0..9600 {
            let phase = 2.0 * core::f32::consts::PI * 1000.0 * k as f32 / FS;
            let out = f.process(IqSample::new(phase.cos(), 0.0));
            if k > 4800 {
                min = min.min(out.magnitude());
                max = max.max(out.magnitude());
            }
        }
        assert!(
            (0.48..0.52).contains(&min) && (0.48..0.52).contains(&max),
            "{min} {max}"
        );
    }
}
