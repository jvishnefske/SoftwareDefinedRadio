//! Transmit chain: audio (or a key) in, baseband I/Q out
//!
//! The mirror of [`super::receiver`]: one [`Transmitter`] produces the
//! complex baseband for the quadrature sampling exciter in every mode.
//!
//! * LSB / USB: the audio, taken as a complex signal with both sidebands,
//!   goes through the channel filter of the wanted sideband (Weaver
//!   generation); no Hilbert transformer.
//! * AM: carrier plus the band-limited audio on the I rail.
//! * FM: the audio steers the phase of a constant-magnitude phasor.
//! * CW: a keyed carrier with a shaped envelope on the I rail (the local
//!   oscillator sits on the transmit frequency).
//!
//! Full scale is a magnitude of 1.0: a full-scale audio tone gives an SSB
//! output of magnitude 1.0, and AM peaks at 1.0 at 100 % modulation.

use super::channel::ChannelFilter;
use super::modulation::IqSample;
use super::receiver::{passband_for, FM_DEVIATION_HZ};
#[cfg(not(feature = "std"))]
use crate::math::F32Ext;
use crate::types::Mode;

/// Rise and fall time of the CW envelope in seconds.
const CW_RAMP_S: f32 = 0.005;

/// AM modulation depth at full-scale audio.
const AM_DEPTH: f32 = 0.9;

/// Samples between renormalisations of the FM phasor.
const RENORM_INTERVAL: u16 = 256;

/// Multi-mode exciter.
pub struct Transmitter {
    sample_rate: f32,
    mode: Mode,
    bandwidth_hz: u32,
    filter: ChannelFilter,
    envelope: f32,
    ramp_step: f32,
    fm_phasor: IqSample,
    renorm: u16,
}

impl Transmitter {
    /// An exciter producing I/Q at `sample_rate` Hz in `mode`.
    #[must_use]
    pub fn new(sample_rate: u32, mode: Mode) -> Self {
        let rate = sample_rate.max(1) as f32;
        let bandwidth_hz = mode.bandwidth_hz();
        Self {
            sample_rate: rate,
            mode,
            bandwidth_hz,
            filter: ChannelFilter::new(rate, passband_for(mode, bandwidth_hz, 0)),
            envelope: 0.0,
            ramp_step: 1.0 / (CW_RAMP_S * rate).max(1.0),
            fm_phasor: IqSample::new(1.0, 0.0),
            renorm: 0,
        }
    }

    /// The sample rate in Hz.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate as u32
    }

    /// The mode.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Changes the mode and clears the modulator state.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.retune();
        self.reset();
    }

    /// Sets the transmitted audio bandwidth in Hz.
    pub fn set_bandwidth_hz(&mut self, bandwidth_hz: u32) {
        self.bandwidth_hz = bandwidth_hz;
        self.retune();
    }

    /// Produces one I/Q sample from one audio sample (full scale ±1.0) and
    /// the key. The key is used in CW only, the audio in the other modes.
    pub fn process(&mut self, audio: f32, key_down: bool) -> IqSample {
        match self.mode {
            Mode::Lsb | Mode::Usb => {
                // Each sideband holds half of a real signal's amplitude.
                self.filter
                    .process(IqSample::new(audio.clamp(-1.0, 1.0), 0.0))
                    .scale(2.0)
            }
            Mode::Am => {
                let limited = self
                    .filter
                    .process(IqSample::new(audio.clamp(-1.0, 1.0), 0.0));
                IqSample::new(0.5 * (1.0 + AM_DEPTH * limited.i), 0.0)
            }
            Mode::Fm => {
                let limited = self
                    .filter
                    .process(IqSample::new(audio.clamp(-1.0, 1.0), 0.0));
                let angle =
                    2.0 * core::f32::consts::PI * FM_DEVIATION_HZ * limited.i / self.sample_rate;
                self.fm_phasor = self
                    .fm_phasor
                    .multiply(IqSample::new(angle.cos(), angle.sin()));
                self.renorm += 1;
                if self.renorm >= RENORM_INTERVAL {
                    self.renorm = 0;
                    self.fm_phasor = self.fm_phasor.normalize();
                }
                self.fm_phasor
            }
            Mode::Cw | Mode::CwR => {
                self.envelope = if key_down {
                    (self.envelope + self.ramp_step).min(1.0)
                } else {
                    (self.envelope - self.ramp_step).max(0.0)
                };
                // Raised-cosine shaping of the linear ramp: no key clicks.
                let shaped = 0.5 - 0.5 * (core::f32::consts::PI * self.envelope).cos();
                IqSample::new(shaped, 0.0)
            }
        }
    }

    /// Whether the CW envelope has fully decayed (always true off CW).
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.envelope <= 0.0
    }

    /// Clears the modulator state.
    pub fn reset(&mut self) {
        self.filter.reset();
        self.envelope = 0.0;
        self.fm_phasor = IqSample::new(1.0, 0.0);
        self.renorm = 0;
    }

    fn retune(&mut self) {
        self.filter
            .set_passband(passband_for(self.mode, self.bandwidth_hz, 0));
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use crate::dsp::receiver::Receiver;
    use crate::radio::state::AgcMode;

    const FS: u32 = 48_000;

    fn audio_tone(freq_hz: f32, k: usize) -> f32 {
        (2.0 * core::f32::consts::PI * freq_hz * k as f32 / FS as f32).sin()
    }

    /// Complex amplitude of `x` at `freq_hz` (signed frequency).
    fn component(x: &[IqSample], freq_hz: f32) -> f32 {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (k, v) in x.iter().enumerate() {
            let phase =
                -2.0 * core::f64::consts::PI * f64::from(freq_hz) * k as f64 / f64::from(FS);
            re += f64::from(v.i) * phase.cos() - f64::from(v.q) * phase.sin();
            im += f64::from(v.i) * phase.sin() + f64::from(v.q) * phase.cos();
        }
        ((re * re + im * im).sqrt() / x.len() as f64) as f32
    }

    fn run(
        tx: &mut Transmitter,
        n: usize,
        audio: impl Fn(usize) -> f32,
        key: bool,
    ) -> Vec<IqSample> {
        (0..n)
            .map(|k| tx.process(audio(k), key))
            .skip(n / 2)
            .collect()
    }

    #[test]
    fn usb_puts_the_tone_above_the_carrier_only() {
        let mut tx = Transmitter::new(FS, Mode::Usb);
        assert_eq!((tx.sample_rate(), tx.mode()), (FS, Mode::Usb));
        let out = run(&mut tx, 19_200, |k| audio_tone(1000.0, k), false);
        let wanted = component(&out, 1000.0);
        let unwanted = component(&out, -1000.0);
        assert!((wanted - 1.0).abs() < 0.05, "{wanted}");
        assert!(20.0 * (unwanted / wanted).log10() < -40.0);
    }

    #[test]
    fn lsb_puts_the_tone_below_the_carrier_only() {
        let mut tx = Transmitter::new(FS, Mode::Lsb);
        let out = run(&mut tx, 19_200, |k| audio_tone(1000.0, k), false);
        let wanted = component(&out, -1000.0);
        assert!((wanted - 1.0).abs() < 0.05);
        assert!(20.0 * (component(&out, 1000.0) / wanted).log10() < -40.0);
    }

    #[test]
    fn am_is_a_carrier_with_two_sidebands() {
        let mut tx = Transmitter::new(FS, Mode::Am);
        let out = run(&mut tx, 19_200, |k| audio_tone(1000.0, k), false);
        assert!((component(&out, 0.0) - 0.5).abs() < 0.01);
        let (upper, lower) = (component(&out, 1000.0), component(&out, -1000.0));
        assert!((upper - 0.5 * AM_DEPTH * 0.5).abs() < 0.02 && (upper - lower).abs() < 0.01);
        assert!(out.iter().all(|s| s.magnitude() <= 1.0));
    }

    #[test]
    fn fm_has_constant_magnitude_and_the_rated_deviation() {
        let mut tx = Transmitter::new(FS, Mode::Fm);
        let out = run(&mut tx, 96_000, |k| audio_tone(1000.0, k), false);
        assert!(out.iter().all(|s| (s.magnitude() - 1.0).abs() < 0.01));
        // Peak phase step per sample = 2*pi*deviation/fs.
        let peak_step = out
            .windows(2)
            .map(|w| w[1].multiply(w[0].conjugate()).phase().abs())
            .fold(0.0f32, f32::max);
        let deviation = peak_step * FS as f32 / (2.0 * core::f32::consts::PI);
        assert!((deviation - FM_DEVIATION_HZ).abs() < 150.0, "{deviation}");
    }

    #[test]
    fn cw_keys_a_shaped_carrier() {
        let mut tx = Transmitter::new(FS, Mode::Cw);
        assert!(tx.is_idle());
        let rise: Vec<f32> = (0..480).map(|_| tx.process(0.0, true).i).collect();
        // 5 ms ramp: monotonic, no step larger than 1 % of full scale.
        assert!(rise.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] < 0.01));
        assert!((rise[479] - 1.0).abs() < 1e-3 && rise[100] > 0.1 && rise[100] < 0.9);
        assert!(!tx.is_idle());
        let fall: Vec<f32> = (0..480).map(|_| tx.process(0.0, false).i).collect();
        assert!(fall.windows(2).all(|w| w[1] <= w[0]));
        assert!(fall[479] == 0.0 && tx.is_idle());
    }

    #[test]
    fn a_receiver_recovers_what_the_transmitter_sends() {
        for mode in [Mode::Usb, Mode::Lsb, Mode::Am] {
            let mut tx = Transmitter::new(FS, mode);
            tx.set_bandwidth_hz(mode.bandwidth_hz());
            let mut rx = Receiver::new(FS, mode);
            rx.set_agc_mode(AgcMode::Off);
            let audio: Vec<f32> = (0..48_000)
                .map(|k| rx.process(tx.process(0.5 * audio_tone(1200.0, k), false).scale(0.5)))
                .skip(24_000)
                .collect();
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for (k, v) in audio.iter().enumerate() {
                let phase = 2.0 * core::f64::consts::PI * 1200.0 * k as f64 / f64::from(FS);
                re += f64::from(*v) * phase.cos();
                im += f64::from(*v) * phase.sin();
            }
            let tone = 2.0 * (re * re + im * im).sqrt() / audio.len() as f64;
            let total = audio.iter().map(|v| f64::from(v * v)).sum::<f64>() / audio.len() as f64;
            let noise = (total - tone * tone / 2.0).max(1e-12);
            let snr_db = 10.0 * (tone * tone / 2.0 / noise).log10();
            assert!(snr_db > 30.0, "{mode:?}: {snr_db} dB");
        }
    }

    #[test]
    fn changing_mode_clears_the_state() {
        let mut tx = Transmitter::new(FS, Mode::Cw);
        tx.process(0.0, true);
        assert!(!tx.is_idle());
        tx.set_mode(Mode::Usb);
        assert!(tx.is_idle());
        assert_eq!(tx.mode(), Mode::Usb);
    }
}
