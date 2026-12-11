//! Receive chain: I/Q in, audio out
//!
//! One [`Receiver`] turns baseband I/Q from the quadrature sampling mixer
//! into audio for every mode, at any sample rate:
//!
//! ```text
//! I/Q -> channel filter (mode passband) -> demodulator -> AGC -> volume
//!                 |
//!                 +-> channel power (S-meter)
//! ```
//!
//! * LSB / USB / CW: the channel filter passes one sideband and the audio
//!   is the real part of what is left (the phasing-free Weaver receiver).
//! * AM: envelope of the filtered channel, DC removed.
//! * FM: phase discriminator after the channel filter.
//!
//! The passband is derived from the mode, the bandwidth and the CW pitch
//! ([`passband_for`]); frequencies are relative to the local oscillator.

use super::agc::{Agc, AgcConfig, SMeter};
use super::channel::{ChannelFilter, Passband};
use super::filter::DcBlocker;
use super::modulation::{FmDemodulator, IqSample};
#[cfg(not(feature = "std"))]
use crate::math::F32Ext;
use crate::radio::state::AgcMode;
use crate::types::Mode;

/// Lower edge of the SSB voice passband in Hz.
pub const SSB_LOW_CUT_HZ: f32 = 200.0;

/// Narrowest selectable bandwidth in Hz.
pub const MIN_BANDWIDTH_HZ: u32 = 50;

/// Widest selectable bandwidth in Hz.
pub const MAX_BANDWIDTH_HZ: u32 = 12_000;

/// Default CW pitch in Hz.
pub const DEFAULT_CW_PITCH_HZ: u16 = 700;

/// Narrow FM deviation the discriminator is scaled for, in Hz.
pub const FM_DEVIATION_HZ: f32 = 2_500.0;

/// Time constant of the channel power average, in seconds.
const POWER_AVERAGE_S: f32 = 0.05;

/// The passband of `mode` with `bandwidth_hz` and CW pitch `cw_pitch_hz`,
/// in Hz relative to the local oscillator.
#[must_use]
pub fn passband_for(mode: Mode, bandwidth_hz: u32, cw_pitch_hz: u16) -> Passband {
    let width = bandwidth_hz.clamp(MIN_BANDWIDTH_HZ, MAX_BANDWIDTH_HZ) as f32;
    let pitch = f32::from(cw_pitch_hz);
    match mode {
        Mode::Usb => Passband::new(SSB_LOW_CUT_HZ, SSB_LOW_CUT_HZ + width),
        Mode::Lsb => Passband::new(SSB_LOW_CUT_HZ, SSB_LOW_CUT_HZ + width).mirrored(),
        Mode::Cw => Passband::new(pitch - 0.5 * width, pitch + 0.5 * width),
        Mode::CwR => Passband::new(pitch - 0.5 * width, pitch + 0.5 * width).mirrored(),
        Mode::Am | Mode::Fm => Passband::new(-0.5 * width, 0.5 * width),
    }
}

/// Multi-mode receiver.
pub struct Receiver {
    sample_rate: f32,
    mode: Mode,
    bandwidth_hz: u32,
    cw_pitch_hz: u16,
    filter: ChannelFilter,
    fm: FmDemodulator,
    am_dc: DcBlocker,
    agc: Agc,
    agc_mode: AgcMode,
    volume: f32,
    power: f32,
    power_alpha: f32,
    peak: f32,
    smeter: SMeter,
}

impl Receiver {
    /// A receiver for I/Q at `sample_rate` Hz, in `mode` with the mode's
    /// default bandwidth, medium AGC and full volume.
    #[must_use]
    pub fn new(sample_rate: u32, mode: Mode) -> Self {
        let rate = sample_rate.max(1) as f32;
        let bandwidth_hz = mode.bandwidth_hz();
        let agc_mode = AgcMode::Medium;
        Self {
            sample_rate: rate,
            mode,
            bandwidth_hz,
            cw_pitch_hz: DEFAULT_CW_PITCH_HZ,
            filter: ChannelFilter::new(rate, passband_for(mode, bandwidth_hz, DEFAULT_CW_PITCH_HZ)),
            fm: FmDemodulator::new(rate, FM_DEVIATION_HZ),
            am_dc: DcBlocker::default(),
            agc: Agc::new(agc_config(sample_rate, agc_mode)),
            agc_mode,
            volume: 1.0,
            power: 0.0,
            power_alpha: 1.0 - (-1.0 / (POWER_AVERAGE_S * rate)).exp(),
            peak: 0.0,
            smeter: SMeter::new(),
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

    /// Changes the mode, keeping the bandwidth setting.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.fm.reset();
        self.am_dc.reset();
        self.retune();
    }

    /// The bandwidth setting in Hz.
    #[must_use]
    pub fn bandwidth_hz(&self) -> u32 {
        self.bandwidth_hz
    }

    /// Sets the bandwidth, limited to
    /// [`MIN_BANDWIDTH_HZ`]`..=`[`MAX_BANDWIDTH_HZ`].
    pub fn set_bandwidth_hz(&mut self, bandwidth_hz: u32) {
        self.bandwidth_hz = bandwidth_hz.clamp(MIN_BANDWIDTH_HZ, MAX_BANDWIDTH_HZ);
        self.retune();
    }

    /// The CW pitch in Hz.
    #[must_use]
    pub fn cw_pitch_hz(&self) -> u16 {
        self.cw_pitch_hz
    }

    /// Sets the CW pitch (the centre of the CW passband).
    pub fn set_cw_pitch_hz(&mut self, pitch_hz: u16) {
        self.cw_pitch_hz = pitch_hz;
        self.retune();
    }

    /// The passband in effect, in Hz relative to the local oscillator.
    #[must_use]
    pub fn passband(&self) -> Passband {
        self.filter.passband()
    }

    /// The AGC mode.
    #[must_use]
    pub fn agc_mode(&self) -> AgcMode {
        self.agc_mode
    }

    /// Sets the AGC mode; `Off` passes the demodulated audio at unity gain.
    pub fn set_agc_mode(&mut self, mode: AgcMode) {
        self.agc_mode = mode;
        self.agc
            .set_config(agc_config(self.sample_rate as u32, mode));
    }

    /// Replaces the AGC timing and levels (the mode stays as reported).
    pub fn set_agc_config(&mut self, config: AgcConfig) {
        self.agc.set_config(config);
    }

    /// The volume, `0.0..=1.0`.
    #[must_use]
    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// Sets the volume, limited to `0.0..=1.0`.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    /// Processes one I/Q sample (full scale ±1.0) into one audio sample.
    pub fn process(&mut self, iq: IqSample) -> f32 {
        let channel = self.filter.process(iq);
        let power = channel.i * channel.i + channel.q * channel.q;
        self.power += self.power_alpha * (power - self.power);

        let demodulated = match self.mode {
            Mode::Lsb | Mode::Usb | Mode::Cw | Mode::CwR => channel.i,
            Mode::Am => self.am_dc.process(power.sqrt()),
            Mode::Fm => self.fm.process(channel),
        };

        let leveled = if matches!(self.agc_mode, AgcMode::Off) {
            demodulated
        } else {
            self.agc.process(demodulated)
        };
        let audio = (leveled * self.volume).clamp(-1.0, 1.0);
        self.peak = self.peak.max(audio.abs());
        audio
    }

    /// Average power in the passband in dB relative to full scale.
    #[must_use]
    pub fn signal_dbfs(&self) -> f32 {
        10.0 * self.power.max(1e-12).log10()
    }

    /// The AGC gain in dB (0 with the AGC off).
    #[must_use]
    pub fn agc_gain_db(&self) -> f32 {
        if matches!(self.agc_mode, AgcMode::Off) {
            0.0
        } else {
            self.agc.gain_db()
        }
    }

    /// The largest audio magnitude since the last call, then cleared.
    pub fn take_peak(&mut self) -> f32 {
        let peak = self.peak;
        self.peak = 0.0;
        peak
    }

    /// Updates and returns the S-meter from the channel power. Not
    /// calibrated to dBm: S9 is 26 dB below full scale, 6 dB per S-unit.
    pub fn smeter(&mut self) -> SMeter {
        self.smeter.update_from_level(self.power.max(0.0).sqrt());
        self.smeter
    }

    /// Clears the filter, demodulator and AGC state.
    pub fn reset(&mut self) {
        self.filter.reset();
        self.fm.reset();
        self.am_dc.reset();
        self.agc.reset();
        self.power = 0.0;
        self.peak = 0.0;
    }

    fn retune(&mut self) {
        self.filter
            .set_passband(passband_for(self.mode, self.bandwidth_hz, self.cw_pitch_hz));
    }
}

/// The AGC timing of `mode` at `sample_rate`.
fn agc_config(sample_rate: u32, mode: AgcMode) -> AgcConfig {
    AgcConfig::from_ms(sample_rate.max(1000), mode.attack_ms(), mode.decay_ms())
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    const FS: u32 = 48_000;

    /// Runs `seconds` of a signal through `rx` and returns the audio of the
    /// second half.
    fn run(rx: &mut Receiver, seconds: f32, signal: impl Fn(f32) -> IqSample) -> Vec<f32> {
        let n = (seconds * rx.sample_rate() as f32) as usize;
        let mut audio = Vec::new();
        for k in 0..n {
            let t = k as f32 / rx.sample_rate() as f32;
            let out = rx.process(signal(t));
            if k >= n / 2 {
                audio.push(out);
            }
        }
        audio
    }

    fn tone(amplitude: f32, freq_hz: f32) -> impl Fn(f32) -> IqSample {
        move |t| {
            let phase = 2.0 * core::f32::consts::PI * freq_hz * t;
            IqSample::new(amplitude * phase.cos(), amplitude * phase.sin())
        }
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| f64::from(v * v)).sum::<f64>() / x.len() as f64).sqrt() as f32
    }

    /// Amplitude of the `freq_hz` component of `x` (single-bin DFT).
    fn component(x: &[f32], freq_hz: f32, fs: u32) -> f32 {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (k, v) in x.iter().enumerate() {
            let phase = 2.0 * core::f64::consts::PI * f64::from(freq_hz) * k as f64 / f64::from(fs);
            re += f64::from(*v) * phase.cos();
            im += f64::from(*v) * phase.sin();
        }
        (2.0 * (re * re + im * im).sqrt() / x.len() as f64) as f32
    }

    fn db(ratio: f32) -> f32 {
        20.0 * ratio.max(1e-9).log10()
    }

    #[test]
    fn passbands_follow_the_mode() {
        assert_eq!(
            passband_for(Mode::Usb, 2700, 700),
            Passband::new(200.0, 2900.0)
        );
        assert_eq!(
            passband_for(Mode::Lsb, 2700, 700),
            Passband::new(-2900.0, -200.0)
        );
        assert_eq!(
            passband_for(Mode::Cw, 500, 700),
            Passband::new(450.0, 950.0)
        );
        assert_eq!(
            passband_for(Mode::CwR, 500, 600),
            Passband::new(-850.0, -350.0)
        );
        assert_eq!(
            passband_for(Mode::Am, 6000, 700),
            Passband::new(-3000.0, 3000.0)
        );
        assert_eq!(
            passband_for(Mode::Fm, 99_000, 700),
            Passband::new(-6000.0, 6000.0)
        );
        assert_eq!(passband_for(Mode::Cw, 1, 700).width_hz(), 50.0);
    }

    #[test]
    fn usb_demodulates_the_upper_sideband_and_rejects_the_lower() {
        let mut rx = Receiver::new(FS, Mode::Usb);
        rx.set_agc_mode(AgcMode::Off);
        let upper = run(&mut rx, 0.5, tone(0.25, 1000.0));
        assert!((component(&upper, 1000.0, FS) - 0.25).abs() < 0.02);
        rx.reset();
        let lower = run(&mut rx, 0.5, tone(0.25, -1000.0));
        assert!(db(rms(&lower) / rms(&upper)) < -40.0);
    }

    #[test]
    fn lsb_demodulates_the_lower_sideband_and_rejects_the_upper() {
        let mut rx = Receiver::new(FS, Mode::Lsb);
        rx.set_agc_mode(AgcMode::Off);
        let lower = run(&mut rx, 0.5, tone(0.25, -1500.0));
        assert!((component(&lower, 1500.0, FS) - 0.25).abs() < 0.02);
        rx.reset();
        let upper = run(&mut rx, 0.5, tone(0.25, 1500.0));
        assert!(db(rms(&upper) / rms(&lower)) < -40.0);
    }

    #[test]
    fn cw_passes_the_pitch_and_rejects_a_signal_300_hz_away() {
        let mut rx = Receiver::new(FS, Mode::Cw);
        rx.set_agc_mode(AgcMode::Off);
        rx.set_bandwidth_hz(200);
        assert_eq!(rx.passband(), Passband::new(600.0, 800.0));
        let on = run(&mut rx, 0.5, tone(0.25, 700.0));
        rx.reset();
        let off = run(&mut rx, 0.5, tone(0.25, 1000.0));
        assert!((component(&on, 700.0, FS) - 0.25).abs() < 0.02);
        assert!(db(rms(&off) / rms(&on)) < -40.0);

        rx.set_cw_pitch_hz(500);
        assert_eq!(
            (rx.cw_pitch_hz(), rx.passband()),
            (500, Passband::new(400.0, 600.0))
        );
        rx.set_mode(Mode::CwR);
        assert_eq!(rx.passband(), Passband::new(-600.0, -400.0));
    }

    #[test]
    fn am_recovers_the_modulating_tone() {
        let mut rx = Receiver::new(FS, Mode::Am);
        rx.set_agc_mode(AgcMode::Off);
        // Carrier 300 Hz off tune, 50 % modulated with 1 kHz.
        let audio = run(&mut rx, 1.0, |t| {
            let envelope = 0.4 * (1.0 + 0.5 * (2.0 * core::f32::consts::PI * 1000.0 * t).sin());
            let phase = 2.0 * core::f32::consts::PI * 300.0 * t;
            IqSample::new(envelope * phase.cos(), envelope * phase.sin())
        });
        let wanted = component(&audio, 1000.0, FS);
        assert!((wanted - 0.2).abs() < 0.02, "{wanted}");
        // The rest (carrier leak, distortion) is at least 30 dB down.
        let rest = (rms(&audio).powi(2) - wanted * wanted / 2.0)
            .max(0.0)
            .sqrt();
        assert!(db(rest / (wanted / core::f32::consts::SQRT_2)) < -30.0);
    }

    #[test]
    fn fm_recovers_the_modulating_tone() {
        let mut rx = Receiver::new(FS, Mode::Fm);
        rx.set_agc_mode(AgcMode::Off);
        // 1 kHz tone at 1.25 kHz peak deviation: half the rated deviation.
        let audio = run(&mut rx, 0.5, |t| {
            let beta = 1250.0 / 1000.0;
            let phase = beta * (2.0 * core::f32::consts::PI * 1000.0 * t).sin();
            IqSample::new(0.5 * phase.cos(), 0.5 * phase.sin())
        });
        let wanted = component(&audio, 1000.0, FS);
        assert!((0.2..0.6).contains(&wanted), "{wanted}");
    }

    #[test]
    fn agc_levels_weak_and_strong_signals() {
        for mode in [AgcMode::Fast, AgcMode::Medium, AgcMode::Slow] {
            let mut rx = Receiver::new(FS, Mode::Usb);
            rx.set_agc_mode(mode);
            assert_eq!(rx.agc_mode(), mode);
            let weak = rms(&run(&mut rx, 6.0, tone(0.01, 1000.0)));
            let weak_gain = rx.agc_gain_db();
            rx.reset();
            let strong = rms(&run(&mut rx, 6.0, tone(0.5, 1000.0)));
            // 34 dB of input range comes out within 6 dB.
            assert!(db(strong / weak).abs() < 6.0, "{mode:?}: {weak} {strong}");
            assert!(weak_gain > rx.agc_gain_db() + 20.0);
        }
        let mut rx = Receiver::new(FS, Mode::Usb);
        rx.set_agc_mode(AgcMode::Off);
        run(&mut rx, 0.1, tone(0.1, 1000.0));
        assert_eq!(rx.agc_gain_db(), 0.0);
        rx.set_agc_config(AgcConfig::default());
    }

    #[test]
    fn meters_follow_the_channel_power() {
        let mut rx = Receiver::new(FS, Mode::Usb);
        run(&mut rx, 0.5, tone(0.1, 1000.0));
        assert!(
            (rx.signal_dbfs() + 20.0).abs() < 1.0,
            "{}",
            rx.signal_dbfs()
        );
        // Out of the passband: nothing on the meter.
        rx.reset();
        run(&mut rx, 0.5, tone(0.1, -1000.0));
        assert!(rx.signal_dbfs() < -55.0);
        // S-units rise 1 per 6 dB.
        let mut weak = Receiver::new(FS, Mode::Usb);
        let mut strong = Receiver::new(FS, Mode::Usb);
        for _ in 0..40 {
            run(&mut weak, 0.1, tone(0.001, 1000.0));
            run(&mut strong, 0.1, tone(0.004, 1000.0));
            weak.smeter();
            strong.smeter();
        }
        assert_eq!(strong.smeter().s_units(), weak.smeter().s_units() + 2);
    }

    #[test]
    fn volume_scales_and_the_peak_is_reported_once() {
        let mut rx = Receiver::new(FS, Mode::Usb);
        rx.set_agc_mode(AgcMode::Off);
        rx.set_volume(0.5);
        assert_eq!(rx.volume(), 0.5);
        let audio = run(&mut rx, 0.5, tone(0.4, 1000.0));
        assert!((component(&audio, 1000.0, FS) - 0.2).abs() < 0.02);
        let peak = rx.take_peak();
        assert!((peak - 0.2).abs() < 0.02, "{peak}");
        assert_eq!(rx.take_peak(), 0.0);
        rx.set_volume(7.0);
        assert_eq!(rx.volume(), 1.0);
    }

    #[test]
    fn works_at_8_khz_with_limited_bandwidth() {
        let mut rx = Receiver::new(8000, Mode::Usb);
        rx.set_agc_mode(AgcMode::Off);
        assert_eq!(
            (rx.sample_rate(), rx.mode(), rx.bandwidth_hz()),
            (8000, Mode::Usb, 2700)
        );
        let upper = run(&mut rx, 1.0, tone(0.25, 1000.0));
        assert!((component(&upper, 1000.0, 8000) - 0.25).abs() < 0.02);
        rx.reset();
        let lower = run(&mut rx, 1.0, tone(0.25, -1000.0));
        assert!(db(rms(&lower) / rms(&upper)) < -40.0);
        rx.set_bandwidth_hz(1_000_000);
        assert_eq!(rx.bandwidth_hz(), MAX_BANDWIDTH_HZ);
    }
}
