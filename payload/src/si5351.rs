//! Si5351A register driver on any `embedded-hal` I2C bus.
//!
//! The frequency plan comes from the radio library
//! (`sdr_radio_core::dsp::si5351_calc::calculate_quadrature`); this module
//! only turns it into register writes: PLL A, multisynths 0 and 1 with the
//! same even divider, the phase offset on CLK1, and a PLL reset when the
//! divider changes (a reset is audible, so retuning within one divider
//! writes the PLL registers only).
//!
//! The bus is generic so the driver runs on the middleware SDK's
//! `mw_payload::i2c::I2c` in the payload and on a recording bus in the
//! host tests.

use embedded_hal::i2c::I2c;
use sdr_radio_core::dsp::si5351_calc::{MsParams, PllParams, calculate_quadrature};

/// Register addresses.
mod reg {
    pub const OUTPUT_ENABLE: u8 = 3;
    pub const CLK0_CONTROL: u8 = 16;
    pub const PLLA_PARAMS: u8 = 26;
    pub const MS0_PARAMS: u8 = 42;
    pub const MS1_PARAMS: u8 = 50;
    pub const CLK0_PHASE: u8 = 165;
    pub const CLK1_PHASE: u8 = 166;
    pub const PLL_RESET: u8 = 177;
    pub const CRYSTAL_LOAD: u8 = 183;
}

/// CLKx control: multisynth source, PLL A, 8 mA drive.
const CLK_CONTROL_ON: u8 = 0x0F;
/// CLKx control: powered down.
const CLK_CONTROL_OFF: u8 = 0x80;
/// Crystal load 10 pF (with the reserved bits the datasheet asks for).
const CRYSTAL_LOAD_10PF: u8 = 0xD2;
/// Reset both PLLs.
const PLL_RESET_BOTH: u8 = 0xA0;
/// Output enable: CLK0 and CLK1 on, the rest off.
const ENABLE_CLK0_CLK1: u8 = 0xFC;

/// Why programming failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<E> {
    /// The bus reported an error (no acknowledge, arbitration).
    Bus(E),
    /// No divider pair reaches this frequency.
    Range,
}

/// The eight parameter bytes of a PLL or multisynth.
fn param_bytes(p1: u32, p2: u32, p3: u32, r_div: u8) -> [u8; 8] {
    [
        ((p3 >> 8) & 0xFF) as u8,
        (p3 & 0xFF) as u8,
        ((r_div & 0x07) << 4) | ((p1 >> 16) & 0x03) as u8,
        ((p1 >> 8) & 0xFF) as u8,
        (p1 & 0xFF) as u8,
        (((p3 >> 12) & 0xF0) | ((p2 >> 16) & 0x0F)) as u8,
        ((p2 >> 8) & 0xFF) as u8,
        (p2 & 0xFF) as u8,
    ]
}

/// The PLL's parameter bytes.
pub fn pll_bytes(pll: &PllParams) -> [u8; 8] {
    let (p1, p2, p3) = pll.to_registers();
    param_bytes(p1, p2, p3, 0)
}

/// A multisynth's parameter bytes.
pub fn ms_bytes(ms: &MsParams) -> [u8; 8] {
    let (p1, p2, p3) = ms.to_registers();
    param_bytes(p1, p2, p3, ms.r_div)
}

/// The synthesizer.
#[derive(Debug)]
pub struct Si5351<I2C> {
    i2c: I2C,
    address: u8,
    xtal_hz: u32,
    initialised: bool,
    divider: Option<u32>,
}

impl<I2C: I2c> Si5351<I2C> {
    /// A synthesizer at `address` on `i2c` with an `xtal_hz` crystal.
    /// Nothing is written until the first [`Si5351::set_quadrature`].
    pub fn new(i2c: I2C, address: u8, xtal_hz: u32) -> Self {
        Si5351 {
            i2c,
            address,
            xtal_hz,
            initialised: false,
            divider: None,
        }
    }

    /// The bus, for tests.
    pub fn bus(&self) -> &I2C {
        &self.i2c
    }

    fn write(&mut self, register: u8, data: &[u8]) -> Result<(), Error<I2C::Error>> {
        let mut frame = [0u8; 9];
        frame[0] = register;
        let end = 1 + data.len().min(8);
        if let (Some(dst), Some(src)) = (frame.get_mut(1..end), data.get(..end - 1)) {
            dst.copy_from_slice(src);
        }
        self.i2c
            .write(self.address, frame.get(..end).unwrap_or(&[]))
            .map_err(Error::Bus)
    }

    fn init(&mut self) -> Result<(), Error<I2C::Error>> {
        self.write(reg::OUTPUT_ENABLE, &[0xFF])?;
        self.write(reg::CRYSTAL_LOAD, &[CRYSTAL_LOAD_10PF])?;
        for clk in 0..3 {
            self.write(reg::CLK0_CONTROL + clk, &[CLK_CONTROL_OFF])?;
        }
        self.initialised = true;
        Ok(())
    }

    /// Programs CLK0 and CLK1 in quadrature for a local oscillator of
    /// `lo_hz` and returns the frequency actually produced.
    pub fn set_quadrature(&mut self, lo_hz: u32) -> Result<u32, Error<I2C::Error>> {
        if lo_hz == 0 {
            return Err(Error::Range);
        }
        let (pll, ms, actual, _error, phase) =
            calculate_quadrature(u64::from(self.xtal_hz), u64::from(lo_hz)).ok_or(Error::Range)?;
        if !self.initialised {
            self.init()?;
        }
        self.write(reg::PLLA_PARAMS, &pll_bytes(&pll))?;
        if self.divider != Some(ms.a) {
            let bytes = ms_bytes(&ms);
            self.write(reg::MS0_PARAMS, &bytes)?;
            self.write(reg::MS1_PARAMS, &bytes)?;
            self.write(reg::CLK0_PHASE, &[0])?;
            self.write(reg::CLK1_PHASE, &[phase & 0x7F])?;
            self.write(reg::CLK0_CONTROL, &[CLK_CONTROL_ON])?;
            self.write(reg::CLK0_CONTROL + 1, &[CLK_CONTROL_ON])?;
            self.write(reg::PLL_RESET, &[PLL_RESET_BOTH])?;
            self.write(reg::OUTPUT_ENABLE, &[ENABLE_CLK0_CLK1])?;
            self.divider = Some(ms.a);
        }
        Ok(u32::try_from(actual).unwrap_or(lo_hz))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};
    use std::vec::Vec;

    /// Records writes; refuses every address but `present`.
    struct Bus {
        present: u8,
        writes: Vec<Vec<u8>>,
    }

    impl ErrorType for Bus {
        type Error = ErrorKind;
    }

    impl I2c for Bus {
        fn transaction(&mut self, address: u8, ops: &mut [Operation<'_>]) -> Result<(), ErrorKind> {
            if address != self.present {
                return Err(ErrorKind::NoAcknowledge(
                    embedded_hal::i2c::NoAcknowledgeSource::Address,
                ));
            }
            for op in ops {
                if let Operation::Write(bytes) = op {
                    self.writes.push(bytes.to_vec());
                }
            }
            Ok(())
        }
    }

    fn synth() -> Si5351<Bus> {
        Si5351::new(
            Bus {
                present: 0x60,
                writes: Vec::new(),
            },
            0x60,
            25_000_000,
        )
    }

    #[test]
    fn the_first_tune_initialises_programs_and_enables() {
        let mut s = synth();
        let actual = s.set_quadrature(7_074_000).unwrap();
        assert!(actual.abs_diff(7_074_000) <= 2, "{actual}");
        let regs: Vec<u8> = s.bus().writes.iter().map(|w| w[0]).collect();
        assert_eq!(
            regs,
            [3, 183, 16, 17, 18, 26, 42, 50, 165, 166, 16, 17, 177, 3]
        );
        let w = &s.bus().writes;
        assert_eq!(w[0], [3, 0xFF], "outputs off while programming");
        assert_eq!(w[5].len(), 9, "PLL A: register and 8 parameter bytes");
        assert_eq!(w[6][1..], w[7][1..], "both multisynths share the divider");
        assert_eq!(w[12], [177, 0xA0]);
        assert_eq!(w[13], [3, 0xFC], "CLK0 and CLK1 enabled");
    }

    #[test]
    fn the_registers_decode_back_to_the_frequency() {
        let mut s = synth();
        s.set_quadrature(14_074_000).unwrap();
        let w = &s.bus().writes;
        let field = |b: &[u8]| {
            let p3 = (u64::from(b[5] & 0xF0) << 12) | (u64::from(b[0]) << 8) | u64::from(b[1]);
            let p1 = (u64::from(b[2] & 3) << 16) | (u64::from(b[3]) << 8) | u64::from(b[4]);
            let p2 = (u64::from(b[5] & 0x0F) << 16) | (u64::from(b[6]) << 8) | u64::from(b[7]);
            (p1, p2, p3)
        };
        // a + b/c = (P1 + 512 + P2/P3) / 128
        let ratio =
            |(p1, p2, p3): (u64, u64, u64)| (p1 as f64 + 512.0 + p2 as f64 / p3 as f64) / 128.0;
        let vco = 25e6 * ratio(field(&w[5][1..]));
        let out = vco / ratio(field(&w[6][1..]));
        assert!((600e6..=900e6).contains(&vco));
        // The clocks run at four times the local oscillator.
        assert!((out / 4.0 - 14_074_000.0).abs() < 2.0, "{out}");
        let divider = ratio(field(&w[6][1..]));
        assert_eq!(divider.fract(), 0.0);
        assert_eq!(divider as u64 % 2, 0, "an even integer divider");
    }

    #[test]
    fn retuning_within_one_divider_writes_the_pll_only() {
        let mut s = synth();
        s.set_quadrature(7_074_000).unwrap();
        let before = s.bus().writes.len();
        s.set_quadrature(7_074_500).unwrap();
        let after: Vec<u8> = s.bus().writes[before..].iter().map(|w| w[0]).collect();
        assert_eq!(after, [26], "no PLL reset, no click");
        // Another band needs another divider and a reset.
        s.set_quadrature(21_200_000).unwrap();
        assert!(s.bus().writes.iter().filter(|w| w[0] == 177).count() == 2);
    }

    #[test]
    fn an_absent_chip_and_an_impossible_frequency_are_errors() {
        let mut s = Si5351::new(
            Bus {
                present: 0x61,
                writes: Vec::new(),
            },
            0x60,
            25_000_000,
        );
        assert!(matches!(s.set_quadrature(7_000_000), Err(Error::Bus(_))));
        assert!(s.bus().writes.is_empty());
        assert_eq!(synth().set_quadrature(0), Err(Error::Range));
    }

    #[test]
    fn parameter_bytes_follow_the_datasheet_layout() {
        // a = 36, b = 0, c = 1: P1 = 128 * 36 - 512 = 4096, P2 = 0, P3 = 1.
        assert_eq!(
            pll_bytes(&PllParams::integer(36)),
            [0, 1, 0, 0x10, 0, 0, 0, 0]
        );
        let ms = MsParams::integer_with_r(8, 3);
        assert_eq!(ms_bytes(&ms)[2] >> 4, 3, "R divider in bits 6:4");
    }
}
