//! The radio's front end as the payload sees it.
//!
//! Everything outside the DSP goes through [`Hardware`]: the Si5351 local
//! oscillator, the T/R relay, the PA, the band filters, the SWR bridge,
//! the paddles and the keyer clock. The payload's implementation is
//! [`crate::board::MwBoard`], built on the middleware SDK's peripherals;
//! the host tests use a recording fake.
//!
//! A node without a front end (one that only demodulates a recorded or
//! remote I/Q stream) is a valid configuration: every method then does
//! nothing, and [`Hardware::has_front_end`] is `false`.

use sdr_radio_core::radio::keyer::PaddleState;
use sdr_radio_core::types::{PowerLevel, SwrReading};

/// Why the front end did not do what it was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwError {
    /// The node has no such peripheral, or refused to open it.
    Unsupported,
    /// The device did not answer on its bus.
    Bus,
    /// The frequency cannot be synthesized.
    Range,
}

/// Where the Si5351 is and what crystal it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SynthConfig {
    /// I2C bus number.
    pub bus: u8,
    /// 7-bit I2C address.
    pub address: u8,
    /// Crystal frequency in Hz.
    pub xtal_hz: u32,
}

impl Default for SynthConfig {
    fn default() -> Self {
        SynthConfig {
            bus: 0,
            address: sdr_radio_core::config::SI5351_I2C_ADDR,
            xtal_hz: sdr_radio_core::config::SI5351_XTAL_FREQ,
        }
    }
}

/// The front end.
pub trait Hardware {
    /// Programs the quadrature local oscillator for `lo_hz` and returns
    /// the frequency actually produced.
    fn set_lo(&mut self, synth: SynthConfig, lo_hz: u32) -> Result<u32, HwError>;

    /// Switches the T/R relay.
    fn set_transmit(&mut self, transmit: bool);

    /// Enables the PA at `power`, or disables it with `None`.
    fn set_pa(&mut self, power: Option<PowerLevel>);

    /// Sets the CW keying line.
    fn set_key(&mut self, down: bool);

    /// Selects the transmit low-pass filter (`Band::lpf_index`).
    fn select_filter(&mut self, lpf_index: u8);

    /// Reads the SWR bridge; `None` without one.
    fn read_swr(&mut self) -> Option<SwrReading>;

    /// Reads the paddles; `None` without them.
    fn read_paddles(&mut self) -> Option<PaddleState>;

    /// Starts or stops the 1 kHz keyer clock
    /// ([`crate::radio::Radio::keyer_clock`] is called per millisecond).
    fn keyer_clock(&mut self, run: bool);

    /// Whether the T/R, PA and key lines exist on this node.
    fn has_front_end(&self) -> bool;
}

/// A recording stand-in for the host tests.
#[cfg(test)]
pub mod fake {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// What the radio asked the front end to do.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum Call {
        /// `set_lo`.
        Lo(u32),
        /// `set_transmit`.
        Transmit(bool),
        /// `set_pa` with the power in percent.
        Pa(Option<u8>),
        /// `set_key`.
        Key(bool),
        /// `select_filter`.
        Filter(u8),
        /// `keyer_clock`.
        Clock(bool),
    }

    /// A front end that records every call.
    #[derive(Debug, Default)]
    pub struct FakeHardware {
        /// Calls in order.
        pub calls: Vec<Call>,
        /// What `read_swr` answers.
        pub swr: Option<SwrReading>,
        /// What `read_paddles` answers.
        pub paddles: Option<PaddleState>,
        /// Whether the synthesizer answers.
        pub synth: bool,
        /// The last synthesizer configuration seen.
        pub synth_config: Option<SynthConfig>,
        /// Whether the keyer clock runs.
        pub clock: bool,
    }

    impl FakeHardware {
        /// A front end with a synthesizer and no SWR bridge or paddles.
        pub fn new() -> Self {
            FakeHardware {
                synth: true,
                ..FakeHardware::default()
            }
        }

        /// The last LO frequency programmed.
        pub fn lo(&self) -> Option<u32> {
            self.calls.iter().rev().find_map(|c| match c {
                Call::Lo(hz) => Some(*hz),
                _ => None,
            })
        }

        /// Forgets the calls so far.
        pub fn clear(&mut self) {
            self.calls.clear();
        }
    }

    impl Hardware for FakeHardware {
        fn set_lo(&mut self, synth: SynthConfig, lo_hz: u32) -> Result<u32, HwError> {
            self.synth_config = Some(synth);
            if !self.synth {
                return Err(HwError::Bus);
            }
            self.calls.push(Call::Lo(lo_hz));
            Ok(lo_hz)
        }

        fn set_transmit(&mut self, transmit: bool) {
            self.calls.push(Call::Transmit(transmit));
        }

        fn set_pa(&mut self, power: Option<PowerLevel>) {
            self.calls.push(Call::Pa(power.map(PowerLevel::as_percent)));
        }

        fn set_key(&mut self, down: bool) {
            self.calls.push(Call::Key(down));
        }

        fn select_filter(&mut self, lpf_index: u8) {
            self.calls.push(Call::Filter(lpf_index));
        }

        fn read_swr(&mut self) -> Option<SwrReading> {
            self.swr
        }

        fn read_paddles(&mut self) -> Option<PaddleState> {
            self.paddles
        }

        fn keyer_clock(&mut self, run: bool) {
            self.clock = run;
            self.calls.push(Call::Clock(run));
        }

        fn has_front_end(&self) -> bool {
            true
        }
    }
}
