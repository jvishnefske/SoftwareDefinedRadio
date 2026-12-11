//! Small complex FFT and the panadapter built on it
//!
//! [`Fft64`] is an in-place radix-2 FFT of 64 complex points, small enough
//! for a payload with one 64 KiB page: its tables and the analyzer's
//! buffers are about 1 KiB (the sliding DFT in [`super::spectrum`] needs
//! 32 KiB of twiddle factors).
//!
//! [`SpectrumAnalyzer`] takes the I/Q stream, captures one Hann-windowed
//! block per frame interval and reports 64 bins across the whole sampled
//! band, from −fs/2 to +fs/2 around the local oscillator, in half-dB steps.

use super::modulation::IqSample;
#[cfg(not(feature = "std"))]
use crate::math::F32Ext;

/// Points of the transform, and bins of a spectrum frame.
pub const FFT_SIZE: usize = 64;

/// log2 of [`FFT_SIZE`].
const FFT_BITS: u32 = 6;

/// dB below full scale of bin value 0.
pub const BIN_FLOOR_DB: f32 = -127.5;

/// Bin value steps per dB.
pub const BIN_STEPS_PER_DB: f32 = 2.0;

/// 64-point complex FFT.
#[derive(Clone, Debug)]
pub struct Fft64 {
    cos: [f32; FFT_SIZE / 2],
    sin: [f32; FFT_SIZE / 2],
}

impl Fft64 {
    /// Builds the twiddle tables.
    #[must_use]
    pub fn new() -> Self {
        let mut cos = [0.0f32; FFT_SIZE / 2];
        let mut sin = [0.0f32; FFT_SIZE / 2];
        for (k, (c, s)) in cos.iter_mut().zip(sin.iter_mut()).enumerate() {
            let angle = -2.0 * core::f32::consts::PI * k as f32 / FFT_SIZE as f32;
            *c = angle.cos();
            *s = angle.sin();
        }
        Self { cos, sin }
    }

    /// Transforms `re`/`im` in place (forward, unscaled).
    pub fn forward(&self, re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE]) {
        for i in 0..FFT_SIZE {
            let j = (i as u32).reverse_bits() >> (32 - FFT_BITS);
            let j = j as usize;
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut half = 1;
        while half < FFT_SIZE {
            let stride = FFT_SIZE / (2 * half);
            let mut start = 0;
            while start < FFT_SIZE {
                for k in 0..half {
                    let (wr, wi) = (self.cos[k * stride], self.sin[k * stride]);
                    let (a, b) = (start + k, start + k + half);
                    let tr = re[b] * wr - im[b] * wi;
                    let ti = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
                start += 2 * half;
            }
            half *= 2;
        }
    }
}

impl Default for Fft64 {
    fn default() -> Self {
        Self::new()
    }
}

/// Converts a power ratio to a bin value: 0 is [`BIN_FLOOR_DB`] or less,
/// 255 is full scale, [`BIN_STEPS_PER_DB`] steps per dB.
#[must_use]
pub fn power_to_bin(power: f32) -> u8 {
    let db = 10.0 * power.max(1e-14).log10();
    ((db - BIN_FLOOR_DB) * BIN_STEPS_PER_DB).clamp(0.0, 255.0) as u8
}

/// The dB value (relative to full scale) a bin value stands for.
#[must_use]
pub fn bin_to_db(bin: u8) -> f32 {
    BIN_FLOOR_DB + f32::from(bin) / BIN_STEPS_PER_DB
}

/// Panadapter: one 64-bin spectrum per frame interval.
#[derive(Clone, Debug)]
pub struct SpectrumAnalyzer {
    fft: Fft64,
    window: [f32; FFT_SIZE],
    re: [f32; FFT_SIZE],
    im: [f32; FFT_SIZE],
    fill: usize,
    /// Samples per frame (at least [`FFT_SIZE`]); 0 = stopped.
    interval: u32,
    /// Samples left to skip before the next capture.
    skip: u32,
}

impl SpectrumAnalyzer {
    /// An analyzer that is stopped until [`SpectrumAnalyzer::set_interval`].
    #[must_use]
    pub fn new() -> Self {
        let mut window = [0.0f32; FFT_SIZE];
        for (n, w) in window.iter_mut().enumerate() {
            let angle = 2.0 * core::f32::consts::PI * n as f32 / FFT_SIZE as f32;
            *w = 0.5 - 0.5 * angle.cos();
        }
        Self {
            fft: Fft64::new(),
            window,
            re: [0.0; FFT_SIZE],
            im: [0.0; FFT_SIZE],
            fill: 0,
            interval: 0,
            skip: 0,
        }
    }

    /// Sets the samples per frame; 0 stops the analyzer. Intervals shorter
    /// than one block are one block.
    pub fn set_interval(&mut self, samples: u32) {
        self.interval = if samples == 0 {
            0
        } else {
            samples.max(FFT_SIZE as u32)
        };
        self.fill = 0;
        self.skip = 0;
    }

    /// The samples per frame; 0 when stopped.
    #[must_use]
    pub fn interval(&self) -> u32 {
        self.interval
    }

    /// Takes one I/Q sample; `true` when a block is complete and
    /// [`SpectrumAnalyzer::frame`] should be read.
    pub fn push(&mut self, iq: IqSample) -> bool {
        if self.interval == 0 {
            return false;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        if self.fill < FFT_SIZE {
            self.re[self.fill] = iq.i * self.window[self.fill];
            self.im[self.fill] = iq.q * self.window[self.fill];
            self.fill += 1;
        }
        self.fill == FFT_SIZE
    }

    /// Computes the spectrum of the captured block into `bins` and starts
    /// waiting for the next frame. Bin 0 is −fs/2, bin 32 the local
    /// oscillator, bin 63 just below +fs/2; values as [`power_to_bin`]
    /// (a full-scale tone on a bin centre reads 255). Returns `false`, and
    /// leaves `bins` alone, when no block is complete.
    pub fn frame(&mut self, bins: &mut [u8; FFT_SIZE]) -> bool {
        if self.fill < FFT_SIZE {
            return false;
        }
        self.fft.forward(&mut self.re, &mut self.im);
        // The Hann window's coherent gain is 1/2.
        let scale = 1.0 / (0.5 * FFT_SIZE as f32);
        for (k, bin) in bins.iter_mut().enumerate() {
            let source = (k + FFT_SIZE / 2) % FFT_SIZE;
            let (re, im) = (self.re[source] * scale, self.im[source] * scale);
            *bin = power_to_bin(re * re + im * im);
        }
        self.fill = 0;
        self.skip = self.interval.saturating_sub(FFT_SIZE as u32);
        true
    }
}

impl Default for SpectrumAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    fn tone(amplitude: f32, cycles_per_block: f32, n: usize) -> IqSample {
        let phase = 2.0 * core::f32::consts::PI * cycles_per_block * n as f32 / FFT_SIZE as f32;
        IqSample::new(amplitude * phase.cos(), amplitude * phase.sin())
    }

    #[test]
    fn fft_of_an_impulse_is_flat() {
        let fft = Fft64::default();
        let (mut re, mut im) = ([0.0f32; FFT_SIZE], [0.0f32; FFT_SIZE]);
        re[0] = 1.0;
        fft.forward(&mut re, &mut im);
        assert!(re.iter().all(|v| (v - 1.0).abs() < 1e-5));
        assert!(im.iter().all(|v| v.abs() < 1e-5));
    }

    #[test]
    fn fft_of_a_complex_tone_is_one_bin() {
        let fft = Fft64::new();
        for bin in [1usize, 5, 31, 40, 63] {
            let (mut re, mut im) = ([0.0f32; FFT_SIZE], [0.0f32; FFT_SIZE]);
            for n in 0..FFT_SIZE {
                let s = tone(1.0, bin as f32, n);
                re[n] = s.i;
                im[n] = s.q;
            }
            fft.forward(&mut re, &mut im);
            for k in 0..FFT_SIZE {
                let mag = (re[k] * re[k] + im[k] * im[k]).sqrt();
                let expected = if k == bin { FFT_SIZE as f32 } else { 0.0 };
                assert!((mag - expected).abs() < 1e-2, "bin {bin} k {k}: {mag}");
            }
        }
    }

    #[test]
    fn fft_matches_a_direct_dft() {
        let fft = Fft64::new();
        let (mut re, mut im) = ([0.0f32; FFT_SIZE], [0.0f32; FFT_SIZE]);
        let mut seed = 12345u32;
        for n in 0..FFT_SIZE {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            re[n] = (seed >> 16) as f32 / 32768.0 - 1.0;
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            im[n] = (seed >> 16) as f32 / 32768.0 - 1.0;
        }
        let (in_re, in_im) = (re, im);
        fft.forward(&mut re, &mut im);
        for k in 0..FFT_SIZE {
            let (mut dr, mut di) = (0.0f64, 0.0f64);
            for n in 0..FFT_SIZE {
                let a = -2.0 * core::f64::consts::PI * (k * n) as f64 / FFT_SIZE as f64;
                dr += f64::from(in_re[n]) * a.cos() - f64::from(in_im[n]) * a.sin();
                di += f64::from(in_re[n]) * a.sin() + f64::from(in_im[n]) * a.cos();
            }
            assert!((f64::from(re[k]) - dr).abs() < 1e-3 && (f64::from(im[k]) - di).abs() < 1e-3);
        }
    }

    #[test]
    fn bin_values_are_half_db_steps() {
        assert_eq!(power_to_bin(1.0), 255);
        assert_eq!(power_to_bin(0.1), 235);
        assert_eq!(power_to_bin(0.0), 0);
        assert_eq!(power_to_bin(100.0), 255);
        assert_eq!(bin_to_db(255), 0.0);
        assert_eq!(bin_to_db(235), -10.0);
        assert_eq!(bin_to_db(0), BIN_FLOOR_DB);
    }

    #[test]
    fn a_stopped_analyzer_takes_nothing() {
        let mut a = SpectrumAnalyzer::default();
        assert_eq!(a.interval(), 0);
        assert!((0..200).all(|n| !a.push(tone(1.0, 3.0, n))));
        let mut bins = [7u8; FFT_SIZE];
        assert!(!a.frame(&mut bins));
        assert_eq!(bins, [7u8; FFT_SIZE]);
    }

    #[test]
    fn a_tone_shows_on_its_bin_at_its_level() {
        let mut a = SpectrumAnalyzer::new();
        a.set_interval(64);
        // +8 cycles per block: 8 bins above the centre; -20 dBFS.
        let ready: Vec<bool> = (0..FFT_SIZE).map(|n| a.push(tone(0.1, 8.0, n))).collect();
        assert!(ready[..63].iter().all(|r| !r) && ready[63]);
        let mut bins = [0u8; FFT_SIZE];
        assert!(a.frame(&mut bins));
        let peak = bins.iter().enumerate().max_by_key(|(_, v)| **v).unwrap();
        assert_eq!(peak.0, 32 + 8);
        assert!(
            (bin_to_db(*peak.1) + 20.0).abs() <= 0.5,
            "{}",
            bin_to_db(*peak.1)
        );
        // Three bins away the Hann window is more than 60 dB down.
        assert!(bin_to_db(bins[32 + 8 + 3]) < -80.0);
        // A negative frequency lands below the centre.
        for n in 0..FFT_SIZE {
            a.push(tone(1.0, -10.0, n));
        }
        assert!(a.frame(&mut bins));
        assert_eq!(
            bins.iter().enumerate().max_by_key(|(_, v)| **v).unwrap(),
            (22, &255)
        );
    }

    #[test]
    fn frames_come_once_per_interval() {
        let mut a = SpectrumAnalyzer::new();
        a.set_interval(10);
        assert_eq!(a.interval(), 64, "an interval is at least one block");
        a.set_interval(480);
        let mut bins = [0u8; FFT_SIZE];
        let mut frames = Vec::new();
        for n in 0..2000 {
            if a.push(tone(0.5, 4.0, n)) {
                assert!(a.frame(&mut bins));
                frames.push(n);
            }
        }
        assert_eq!(frames, [63, 543, 1023, 1503, 1983]);
    }
}
