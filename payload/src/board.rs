//! The front end on the middleware SDK's peripherals.
//!
//! [`MwBoard`] implements [`Hardware`] with what the payload ABI offers:
//!
//! | radio function            | SDK peripheral                         |
//! |---------------------------|----------------------------------------|
//! | Si5351 local oscillator   | `i2c::I2c` (bus and address settable)  |
//! | T/R relay, PA enable, key | `gpio::Output`                         |
//! | transmit low-pass filters | five `gpio::Output`, one high          |
//! | PA drive level            | `pwm::PwmChannel` duty                 |
//! | SWR bridge                | `adc::read` forward and reflected      |
//! | paddles                   | `gpio::Input` with edge interrupts     |
//! | keyer clock               | `timer::Timer`, 1 kHz                  |
//!
//! The SDK names GPIO and ADC pins by number and maps PWM timers and I2C
//! buses to pins per board; [`Pins`] is this radio's assignment. No base
//! firmware has a board definition for the transceiver yet, so
//! [`Pins::DEFAULT`] is a placeholder to be matched to the board profile.
//!
//! Every peripheral is optional: one the node does not have (all of them
//! on `mw-posix-node`) is left out and its calls do nothing. Without the
//! T/R, PA and key outputs the node has no front end and the payload is a
//! DSP-only radio on its streams.

use mw_payload::gpio::{Edge, Input, Output};
use mw_payload::i2c::I2c;
use mw_payload::irq::Event;
use mw_payload::pwm::{Pwm, PwmChannel};
use mw_payload::timer::Timer;
use mw_payload::{Pull, adc};
use sdr_radio_core::radio::keyer::PaddleState;
use sdr_radio_core::types::{PowerLevel, SwrReading};

use crate::hardware::{Hardware, HwError, SynthConfig};
use crate::si5351::{Error, Si5351};

/// I2C clock for the synthesizer, in Hz.
const I2C_HZ: u32 = 400_000;

/// Period of the keyer clock, in µs.
const KEYER_PERIOD_US: u32 = 1000;

/// The radio's pin assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pins {
    /// T/R relay: high = transmit.
    pub tr: u8,
    /// PA enable: high = on.
    pub pa_enable: u8,
    /// CW key line: high = carrier.
    pub key: u8,
    /// Transmit low-pass filter selects, by `Band::lpf_index`.
    pub lpf: [u8; 5],
    /// Dit paddle input, active low.
    pub dit: u8,
    /// Dah paddle input, active low.
    pub dah: u8,
    /// ADC pin of the SWR bridge's forward detector.
    pub swr_forward: u8,
    /// ADC pin of the SWR bridge's reflected detector.
    pub swr_reflected: u8,
    /// PWM timer of the PA drive level.
    pub pa_timer: u8,
    /// PWM channel of the PA drive level.
    pub pa_channel: u8,
    /// PWM frequency of the PA drive level, in Hz.
    pub pa_pwm_hz: u32,
    /// Hardware timer of the keyer clock.
    pub keyer_timer: u8,
}

impl Pins {
    /// The placeholder assignment.
    pub const DEFAULT: Pins = Pins {
        tr: 2,
        pa_enable: 3,
        key: 4,
        lpf: [5, 6, 7, 8, 9],
        dit: 10,
        dah: 11,
        swr_forward: 0,
        swr_reflected: 1,
        pa_timer: 0,
        pa_channel: 0,
        pa_pwm_hz: 20_000,
        keyer_timer: 0,
    };
}

/// What [`MwBoard::open`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Found {
    /// T/R, PA enable and key outputs.
    pub front_end: bool,
    /// All five filter selects.
    pub filters: bool,
    /// The PA drive PWM.
    pub pa_drive: bool,
    /// Both paddle inputs.
    pub paddles: bool,
}

/// The front end on the SDK's peripherals.
pub struct MwBoard {
    pins: Pins,
    tr: Option<Output>,
    pa_enable: Option<Output>,
    key: Option<Output>,
    lpf: [Option<Output>; 5],
    dit: Option<Input>,
    dah: Option<Input>,
    pa_pwm: Option<Pwm>,
    pa_drive: Option<PwmChannel>,
    synth: Option<(SynthConfig, Si5351<I2c>)>,
    clock: Option<Timer>,
}

impl MwBoard {
    /// Opens every peripheral the node offers on `pins`.
    pub fn open(pins: Pins) -> Self {
        let paddle = |pin: u8| {
            let mut input = Input::new(pin, Pull::Up).ok()?;
            input.enable_irq(Edge::Falling).ok()?;
            Some(input)
        };
        let (dit, dah) = (paddle(pins.dit), paddle(pins.dah));
        let pa_pwm = Pwm::open(pins.pa_timer, pins.pa_pwm_hz).ok();
        let pa_drive = pa_pwm
            .as_ref()
            .and_then(|pwm| pwm.channel(pins.pa_channel).ok());
        MwBoard {
            pins,
            tr: Output::new(pins.tr).ok(),
            pa_enable: Output::new(pins.pa_enable).ok(),
            key: Output::new(pins.key).ok(),
            lpf: pins.lpf.map(|pin| Output::new(pin).ok()),
            dit,
            dah,
            pa_pwm,
            pa_drive,
            synth: None,
            clock: None,
        }
    }

    /// Which parts of the front end opened.
    pub fn found(&self) -> Found {
        Found {
            front_end: self.has_front_end(),
            filters: self.lpf.iter().all(Option::is_some),
            pa_drive: self.pa_pwm.is_some() && self.pa_drive.is_some(),
            paddles: self.dit.is_some() && self.dah.is_some(),
        }
    }

    /// Whether `event` is an alarm of the keyer clock.
    pub fn is_keyer_alarm(&self, event: &Event) -> bool {
        matches!(event, Event::Timer { id, .. } if *id == self.pins.keyer_timer)
    }

    /// Whether `event` is an edge on a paddle.
    pub fn is_paddle_edge(&self, event: &Event) -> bool {
        matches!(event, Event::Gpio { pin, .. } if *pin == self.pins.dit || *pin == self.pins.dah)
    }
}

fn write(output: &mut Option<Output>, high: bool) {
    if let Some(pin) = output {
        // A pin that opened does not fail to write; nothing to recover.
        let _ = pin.set(high);
    }
}

impl Hardware for MwBoard {
    fn set_lo(&mut self, config: SynthConfig, lo_hz: u32) -> Result<u32, HwError> {
        if !matches!(&self.synth, Some((current, _)) if *current == config) {
            let bus = I2c::open(config.bus, I2C_HZ).map_err(|_| HwError::Unsupported)?;
            self.synth = Some((config, Si5351::new(bus, config.address, config.xtal_hz)));
        }
        let Some((_, synth)) = self.synth.as_mut() else {
            return Err(HwError::Unsupported);
        };
        match synth.set_quadrature(lo_hz) {
            Ok(actual) => Ok(actual),
            Err(Error::Range) => Err(HwError::Range),
            Err(Error::Bus(_)) => {
                // Start from the chip's reset state when it answers again.
                self.synth = None;
                Err(HwError::Bus)
            }
        }
    }

    fn set_transmit(&mut self, transmit: bool) {
        write(&mut self.tr, transmit);
    }

    fn set_pa(&mut self, power: Option<PowerLevel>) {
        if let Some(drive) = self.pa_drive.as_mut() {
            let duty = power.map_or(0, PowerLevel::as_pwm_duty);
            let _ = drive.set_duty(duty);
        }
        write(&mut self.pa_enable, power.is_some());
    }

    fn set_key(&mut self, down: bool) {
        write(&mut self.key, down);
    }

    fn select_filter(&mut self, lpf_index: u8) {
        for (index, pin) in self.lpf.iter_mut().enumerate() {
            write(pin, index == usize::from(lpf_index));
        }
    }

    fn read_swr(&mut self) -> Option<SwrReading> {
        let forward = adc::read(self.pins.swr_forward).ok()?;
        let reflected = adc::read(self.pins.swr_reflected).ok()?;
        Some(SwrReading { forward, reflected })
    }

    fn read_paddles(&mut self) -> Option<PaddleState> {
        let dit = self.dit.as_ref()?.is_high().ok()?;
        let dah = self.dah.as_ref()?.is_high().ok()?;
        Some(PaddleState::new(!dit, !dah))
    }

    fn keyer_clock(&mut self, run: bool) {
        match (run, self.clock.take()) {
            (true, None) => {
                self.clock = Timer::start_periodic(self.pins.keyer_timer, KEYER_PERIOD_US).ok();
            }
            (true, running) => self.clock = running,
            (false, Some(timer)) => {
                let _ = timer.stop();
            }
            (false, None) => {}
        }
    }

    fn has_front_end(&self) -> bool {
        self.tr.is_some() && self.pa_enable.is_some() && self.key.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_a_node_nothing_opens_and_every_call_is_harmless() {
        // The SDK's host stand-ins answer Unsupported, like a node
        // without peripherals.
        let mut board = MwBoard::open(Pins::DEFAULT);
        assert_eq!(board.found(), Found::default());
        assert!(!board.has_front_end());
        assert_eq!(
            board.set_lo(SynthConfig::default(), 7_074_000),
            Err(HwError::Unsupported)
        );
        board.set_transmit(true);
        board.set_pa(Some(PowerLevel::MAX));
        board.set_key(true);
        board.select_filter(2);
        board.keyer_clock(true);
        board.keyer_clock(false);
        assert!(board.read_swr().is_none());
        assert!(board.read_paddles().is_none());
    }

    #[test]
    fn events_are_matched_to_the_keyer_clock_and_the_paddles() {
        let board = MwBoard::open(Pins::DEFAULT);
        let alarm = |id| Event::Timer {
            id,
            periods: 1,
            time_us: 0,
        };
        assert!(board.is_keyer_alarm(&alarm(Pins::DEFAULT.keyer_timer)));
        assert!(!board.is_keyer_alarm(&alarm(3)));
        let edge = |pin| Event::Gpio {
            pin,
            high: false,
            time_us: 0,
        };
        assert!(board.is_paddle_edge(&edge(Pins::DEFAULT.dit)));
        assert!(board.is_paddle_edge(&edge(Pins::DEFAULT.dah)));
        assert!(!board.is_paddle_edge(&edge(Pins::DEFAULT.tr)));
        assert!(!board.is_paddle_edge(&alarm(0)));
    }
}
