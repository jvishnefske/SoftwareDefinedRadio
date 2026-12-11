//! The transceiver: control API, transmit sequencing and the streams.
//!
//! [`Radio`] is the whole application as plain logic. It owns the radio
//! library's receiver, exciter, state machine, transmit controller and
//! keyers, and is driven from four entry points that map one to one onto
//! the payload's exports:
//!
//! * [`Radio::request`] — a request on one of the served keys;
//! * [`Radio::on_iq`] — a batch on the `iq` channel: demodulated audio
//!   goes out on `audio`, spectrum frames on `spectrum`;
//! * [`Radio::on_tx_audio`] — a batch on the `tx_audio` channel: while
//!   transmitting, baseband I/Q goes out on `tx_iq`;
//! * [`Radio::poll`] — time: the keyers, the T/R sequence, SWR protection
//!   and the periodic status and meter publications.
//!
//! It is generic over the front end ([`Hardware`]), the stream outputs
//! (the SDK's `Output`) and the publisher of status keys, so the host
//! tests run exactly this code against fakes.

use middleware::stream::samples::{
    self, BatchHeader, MAX_BATCH, MAX_BATCH_DATA, SampleFormat, SensorKind,
};
use mw_payload::channel::Output;
use mw_payload::serve::HandlerError;
use sdr_api as api;
use sdr_radio_core::dsp::agc::AgcConfig;
use sdr_radio_core::dsp::fft::{FFT_SIZE, SpectrumAnalyzer};
use sdr_radio_core::dsp::modulation::IqSample;
use sdr_radio_core::dsp::receiver::{MAX_BANDWIDTH_HZ, MIN_BANDWIDTH_HZ, Receiver};
use sdr_radio_core::dsp::transmitter::Transmitter;
use sdr_radio_core::protocol::{CatCommand, CatParser, CatResponse};
use sdr_radio_core::radio::keyer::{Keyer, KeyerMode};
use sdr_radio_core::radio::state::{AgcMode, RadioState};
use sdr_radio_core::radio::transmit::{TxAction, TxController, TxState};
use sdr_radio_core::types::{Band, Frequency, Mode, PowerLevel, SwrReading};

use crate::hardware::{Hardware, SynthConfig};
use crate::keying::TextKeyer;

/// Sample rate assumed until the first batch names one.
pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;

/// Most I/Q pairs in one message: a batch carries [`MAX_BATCH_DATA`]
/// bytes, four per pair.
pub const MAX_PAIRS: usize = MAX_BATCH_DATA / 4;

/// Most mono samples in one message.
pub const MAX_MONO: usize = MAX_BATCH_DATA / 2;

/// The payload's version, from the crate version.
pub const VERSION: [u8; 3] = [
    parse_u8(env!("CARGO_PKG_VERSION_MAJOR")),
    parse_u8(env!("CARGO_PKG_VERSION_MINOR")),
    parse_u8(env!("CARGO_PKG_VERSION_PATCH")),
];

/// Period of the state publication without changes, in ms.
const STATUS_PERIOD_MS: u32 = 1000;
/// Period of the meter publication, in ms.
const METER_PERIOD_MS: u32 = 200;
/// A stream counts as live for this long after its last batch, in ms.
const LIVE_MS: u32 = 1000;
/// Semi break-in: CW stays in transmit this long after the last key-up.
const CW_HANG_MS: u32 = 300;
/// Longest step [`Radio::poll`] takes at once, in ms.
const MAX_STEP_MS: u32 = 100;
/// The SWR bridge is read at most this often, in ms.
const SWR_PERIOD_MS: u32 = 10;
/// Forward readings below this (of 4095) are no transmitter output: there
/// is no SWR to compute from them, and the bridge reads 0 for the first
/// milliseconds after the PA is enabled.
const MIN_FORWARD_RAW: u16 = 64;
/// Scale of an `i16` sample to ±1.0.
const I16_SCALE: f32 = 1.0 / 32768.0;

const fn parse_u8(text: &str) -> u8 {
    let bytes = text.as_bytes();
    let mut value = 0u8;
    let mut i = 0;
    while i < bytes.len() {
        value = value.wrapping_mul(10).wrapping_add(bytes[i] - b'0');
        i += 1;
    }
    value
}

/// Where status publications go.
pub trait Publisher {
    /// Publishes `data` on `key`; a failure is the publisher's to count.
    fn publish(&mut self, key: &str, data: &[u8]);
}

/// The stream outputs; `None` for a channel the binding left unbound.
pub struct Outputs<O> {
    /// The `audio` channel.
    pub audio: Option<O>,
    /// The `tx_iq` channel.
    pub tx_iq: Option<O>,
    /// The `spectrum` channel.
    pub spectrum: Option<O>,
}

fn mode_to_api(mode: Mode) -> api::Mode {
    match mode {
        Mode::Lsb => api::Mode::Lsb,
        Mode::Usb => api::Mode::Usb,
        Mode::Cw => api::Mode::Cw,
        Mode::CwR => api::Mode::CwR,
        Mode::Am => api::Mode::Am,
        Mode::Fm => api::Mode::Fm,
    }
}

fn mode_from_api(mode: api::Mode) -> Mode {
    match mode {
        api::Mode::Lsb => Mode::Lsb,
        api::Mode::Usb => Mode::Usb,
        api::Mode::Cw => Mode::Cw,
        api::Mode::CwR => Mode::CwR,
        api::Mode::Am => Mode::Am,
        api::Mode::Fm => Mode::Fm,
    }
}

fn agc_to_api(mode: AgcMode) -> api::AgcMode {
    match mode {
        AgcMode::Off => api::AgcMode::Off,
        AgcMode::Fast => api::AgcMode::Fast,
        AgcMode::Medium => api::AgcMode::Medium,
        AgcMode::Slow => api::AgcMode::Slow,
    }
}

fn agc_from_api(mode: api::AgcMode) -> AgcMode {
    match mode {
        api::AgcMode::Off => AgcMode::Off,
        api::AgcMode::Fast => AgcMode::Fast,
        api::AgcMode::Medium => AgcMode::Medium,
        api::AgcMode::Slow => AgcMode::Slow,
    }
}

fn keyer_from_api(mode: api::KeyerMode) -> KeyerMode {
    match mode {
        api::KeyerMode::Straight => KeyerMode::Straight,
        api::KeyerMode::IambicA => KeyerMode::IambicA,
        api::KeyerMode::IambicB => KeyerMode::IambicB,
        api::KeyerMode::Bug => KeyerMode::Bug,
        api::KeyerMode::Ultimatic => KeyerMode::Ultimatic,
    }
}

fn band_to_api(band: Option<Band>) -> u8 {
    match band {
        Some(Band::M80) => api::Band::M80 as u8,
        Some(Band::M40) => api::Band::M40 as u8,
        Some(Band::M30) => api::Band::M30 as u8,
        Some(Band::M20) => api::Band::M20 as u8,
        Some(Band::M17) => api::Band::M17 as u8,
        Some(Band::M15) => api::Band::M15 as u8,
        None => api::BAND_NONE,
    }
}

fn band_from_api(band: api::Band) -> Band {
    match band {
        api::Band::M80 => Band::M80,
        api::Band::M40 => Band::M40,
        api::Band::M30 => Band::M30,
        api::Band::M20 => Band::M20,
        api::Band::M17 => Band::M17,
        api::Band::M15 => Band::M15,
    }
}

fn tx_state_to_api(state: TxState) -> api::TxState {
    match state {
        TxState::Rx => api::TxState::Rx,
        TxState::SwitchingToTx => api::TxState::SwitchingToTx,
        TxState::Tx => api::TxState::Tx,
        TxState::SwitchingToRx => api::TxState::SwitchingToRx,
        TxState::Inhibited => api::TxState::Inhibited,
    }
}

/// Converts a ±1.0 sample to `i16`, saturating.
fn to_i16(sample: f32) -> i16 {
    (sample * 32767.0) as i16
}

/// Publishes on `out` when bound; `false` when the node refused it.
fn send<O: Output>(out: &mut Option<O>, data: &[u8]) -> bool {
    match out {
        Some(o) => o.publish(data).is_ok(),
        None => true,
    }
}

/// The transceiver.
pub struct Radio<H: Hardware, O: Output, P: Publisher> {
    hw: H,
    out: Outputs<O>,
    publisher: P,

    state: RadioState,
    txc: TxController,
    rx: Receiver,
    tx: Transmitter,
    spectrum: SpectrumAnalyzer,
    spectrum_fps: u8,
    spectrum_seq: u32,
    agc_timing: Option<(u16, u16, u16)>,
    volume: u8,

    paddle_keyer: Keyer,
    keyer_mode: api::KeyerMode,
    keyer_wpm: u8,
    text: TextKeyer,
    cat: CatParser,
    ptt: bool,
    api_key: bool,
    key_down: bool,
    cw_hang_ms: u32,
    clock_running: bool,

    synth: SynthConfig,
    synth_ok: bool,
    lo_request: Option<u32>,
    lo_hz: u32,
    filter_index: Option<u8>,
    pa_power: Option<u8>,
    swr: Option<SwrReading>,
    swr_trips_at_ptt: u32,

    now_ms: u32,
    last_poll_ms: Option<u32>,
    last_iq_ms: Option<u32>,
    last_tx_audio_ms: Option<u32>,
    status_age_ms: u32,
    meter_age_ms: u32,
    second_age_ms: u32,
    swr_age_ms: u32,

    iq_next: Option<u64>,
    audio_index: u64,
    tx_index: u64,
    iq_batches: u32,
    iq_lost: u32,
    audio_batches: u32,
    dropped: u32,
    iq_clip: bool,
    seq: u32,
    published_seq: Option<u32>,
}

impl<H: Hardware, O: Output, P: Publisher> Radio<H, O, P> {
    /// A radio on 7.074 MHz USB, receiving, at half power, with medium AGC, full volume
    /// and the spectrum off. Programs the local oscillator.
    pub fn new(hw: H, out: Outputs<O>, publisher: P) -> Self {
        let frequency = Frequency::from_hz(sdr_radio_core::config::DEFAULT_FREQUENCY_HZ)
            .unwrap_or_else(|| RadioState::default().frequency());
        let mode = sdr_radio_core::config::DEFAULT_MODE;
        let state = RadioState::new(frequency).with_mode(mode);
        let mut radio = Radio {
            hw,
            out,
            publisher,
            state,
            txc: TxController::new(),
            rx: Receiver::new(DEFAULT_SAMPLE_RATE, mode),
            tx: Transmitter::new(DEFAULT_SAMPLE_RATE, mode),
            spectrum: SpectrumAnalyzer::new(),
            spectrum_fps: 0,
            spectrum_seq: 0,
            agc_timing: None,
            volume: 100,
            paddle_keyer: Keyer::new(1000),
            keyer_mode: api::KeyerMode::IambicB,
            keyer_wpm: Keyer::DEFAULT_WPM,
            text: TextKeyer::new(Keyer::DEFAULT_WPM),
            cat: CatParser::new(),
            ptt: false,
            api_key: false,
            key_down: false,
            cw_hang_ms: 0,
            clock_running: false,
            synth: SynthConfig::default(),
            synth_ok: false,
            lo_request: None,
            lo_hz: 0,
            filter_index: None,
            pa_power: None,
            swr: None,
            swr_trips_at_ptt: 0,
            now_ms: 0,
            last_poll_ms: None,
            last_iq_ms: None,
            last_tx_audio_ms: None,
            status_age_ms: 0,
            meter_age_ms: 0,
            second_age_ms: 0,
            swr_age_ms: 0,
            iq_next: None,
            audio_index: 0,
            tx_index: 0,
            iq_batches: 0,
            iq_lost: 0,
            audio_batches: 0,
            dropped: 0,
            iq_clip: false,
            seq: 0,
            published_seq: None,
        };
        radio.paddle_keyer.set_mode(KeyerMode::IambicB);
        radio.txc.set_power(radio.state.power());
        radio.retune(true);
        radio
    }

    /// The front end.
    pub fn hardware(&mut self) -> &mut H {
        &mut self.hw
    }

    /// The stream outputs.
    pub fn outputs(&mut self) -> &mut Outputs<O> {
        &mut self.out
    }

    /// The status publisher.
    pub fn publisher(&mut self) -> &mut P {
        &mut self.publisher
    }

    fn is_cw(&self) -> bool {
        matches!(self.state.mode(), Mode::Cw | Mode::CwR)
    }

    /// Whether the transmit LO is (or is about to be) in use.
    fn tx_active(&self) -> bool {
        matches!(self.txc.state(), TxState::SwitchingToTx | TxState::Tx)
    }

    /// The local oscillator frequency for the current state: the dial
    /// frequency, moved by RIT on receive and, in CW receive, by the
    /// pitch so that a signal on the dial frequency is heard at the pitch.
    fn wanted_lo(&self) -> u32 {
        if self.tx_active() {
            return self.state.tx_frequency().as_hz();
        }
        let rx = self.state.rx_frequency().as_hz();
        let pitch = u32::from(self.rx.cw_pitch_hz());
        match self.state.mode() {
            Mode::Cw => rx.saturating_sub(pitch),
            Mode::CwR => rx.saturating_add(pitch),
            _ => rx,
        }
    }

    /// Programs the synthesizer and the band filter when they changed
    /// (or always, with `force`).
    fn retune(&mut self, force: bool) {
        let lo = self.wanted_lo();
        if force || self.lo_request != Some(lo) {
            self.lo_request = Some(lo);
            match self.hw.set_lo(self.synth, lo) {
                Ok(actual) => {
                    self.synth_ok = true;
                    self.lo_hz = actual;
                }
                Err(_) => {
                    self.synth_ok = false;
                    self.lo_hz = lo;
                }
            }
        }
        let filter = self.state.band().map(Band::lpf_index);
        if let Some(index) = filter
            && (force || self.filter_index != filter)
        {
            self.hw.select_filter(index);
        }
        self.filter_index = filter;
    }

    fn apply_agc(&mut self) {
        self.rx.set_agc_mode(self.state.agc_mode());
        if let Some((attack_ms, decay_ms, hang_ms)) = self.agc_timing {
            let per_ms = self.rx.sample_rate() / 1000;
            self.rx.set_agc_config(AgcConfig {
                attack_samples: u32::from(attack_ms) * per_ms,
                decay_samples: u32::from(decay_ms) * per_ms,
                hang_samples: u32::from(hang_ms) * per_ms,
                ..AgcConfig::default()
            });
        }
    }

    fn apply_spectrum_rate(&mut self) {
        let interval = match self.spectrum_fps {
            0 => 0,
            fps => self.rx.sample_rate() / u32::from(fps),
        };
        self.spectrum.set_interval(interval);
    }

    /// Rebuilds the receiver for a new I/Q rate, keeping every setting.
    fn set_rx_rate(&mut self, rate: u32) {
        if rate == self.rx.sample_rate() {
            return;
        }
        let (bandwidth, pitch, volume) = (
            self.rx.bandwidth_hz(),
            self.rx.cw_pitch_hz(),
            self.rx.volume(),
        );
        self.rx = Receiver::new(rate, self.state.mode());
        self.rx.set_bandwidth_hz(bandwidth);
        self.rx.set_cw_pitch_hz(pitch);
        self.rx.set_volume(volume);
        self.apply_agc();
        self.apply_spectrum_rate();
        self.seq = self.seq.wrapping_add(1);
    }

    fn set_tx_rate(&mut self, rate: u32) {
        if rate != self.tx.sample_rate() {
            self.tx = Transmitter::new(rate, self.state.mode());
        }
    }

    /// Carries out one command; the status to answer.
    pub fn apply(&mut self, command: api::Command<'_>) -> api::Status {
        use api::{Command, Status};
        let status = match command {
            Command::Frequency(hz) => match Frequency::from_hz(hz) {
                None => Status::OutOfRange,
                Some(f) if self.tx_active() && Band::from_frequency(f).is_none() => Status::Refused,
                Some(f) => {
                    self.state = self.state.with_frequency(f);
                    self.retune(false);
                    Status::Ok
                }
            },
            Command::Mode(mode) => {
                self.set_mode(mode_from_api(mode));
                Status::Ok
            }
            Command::Bandwidth(hz) => {
                if (MIN_BANDWIDTH_HZ..=MAX_BANDWIDTH_HZ).contains(&u32::from(hz)) {
                    self.rx.set_bandwidth_hz(u32::from(hz));
                    self.tx.set_bandwidth_hz(u32::from(hz));
                    Status::Ok
                } else {
                    Status::OutOfRange
                }
            }
            Command::Agc(mode) => {
                self.state = self.state.with_agc(agc_from_api(mode));
                self.agc_timing = None;
                self.apply_agc();
                Status::Ok
            }
            Command::AgcTiming {
                attack_ms,
                decay_ms,
                hang_ms,
            } => {
                let time = 1..=10_000;
                if time.contains(&attack_ms) && time.contains(&decay_ms) && hang_ms <= 10_000 {
                    self.agc_timing = Some((attack_ms, decay_ms, hang_ms));
                    self.apply_agc();
                    Status::Ok
                } else {
                    Status::OutOfRange
                }
            }
            Command::Volume(volume) if volume <= 100 => {
                self.volume = volume;
                self.rx.set_volume(f32::from(volume) / 100.0);
                Status::Ok
            }
            Command::Power(percent) if percent <= 100 => {
                let power = PowerLevel::from_percent(percent);
                self.state = self.state.with_power(power);
                self.txc.set_power(power);
                Status::Ok
            }
            Command::Volume(_) | Command::Power(_) => Status::OutOfRange,
            Command::Ptt(on) => self.set_ptt(on),
            Command::KeyerSpeed(wpm) => {
                if (Keyer::MIN_WPM..=Keyer::MAX_WPM).contains(&wpm) {
                    self.keyer_wpm = wpm;
                    self.paddle_keyer.set_wpm(wpm);
                    self.text.set_wpm(wpm);
                    Status::Ok
                } else {
                    Status::OutOfRange
                }
            }
            Command::KeyerMode(mode) => {
                self.keyer_mode = mode;
                self.paddle_keyer.set_mode(keyer_from_api(mode));
                Status::Ok
            }
            Command::CwPitch(hz) => {
                if (300..=1200).contains(&hz) {
                    self.rx.set_cw_pitch_hz(hz);
                    self.paddle_keyer.set_sidetone(hz);
                    self.retune(false);
                    Status::Ok
                } else {
                    Status::OutOfRange
                }
            }
            Command::Band(band) => {
                let band = band_from_api(band);
                match Frequency::from_hz(band.start_hz()) {
                    Some(f) => {
                        self.state = self.state.with_frequency(f);
                        self.set_mode(band.default_mode());
                        Status::Ok
                    }
                    None => Status::OutOfRange,
                }
            }
            Command::Rit(hz) => {
                if (-9999..=9999).contains(&hz) {
                    self.state = self.state.clear_rit();
                    if hz != 0 {
                        self.state = self.state.with_rit_offset(i32::from(hz)).toggle_rit();
                    }
                    self.retune(false);
                    Status::Ok
                } else {
                    Status::OutOfRange
                }
            }
            Command::SpectrumRate(fps) => {
                if fps <= 20 {
                    self.spectrum_fps = fps;
                    self.apply_spectrum_rate();
                    Status::Ok
                } else {
                    Status::OutOfRange
                }
            }
            Command::Key(down) => {
                if !self.is_cw() || (down && self.state.band().is_none()) {
                    Status::Refused
                } else {
                    self.api_key = down;
                    self.update_keying(0);
                    Status::Ok
                }
            }
            Command::CwText(text) => {
                if self.is_cw() && self.state.band().is_some() && self.text.send(text) {
                    self.update_keying(0);
                    Status::Ok
                } else {
                    Status::Refused
                }
            }
            Command::Synth {
                bus,
                address,
                xtal_hz,
            } => {
                let known_xtal = xtal_hz == 25_000_000 || xtal_hz == 27_000_000;
                if bus > 1 || address > 0x7F || !known_xtal {
                    Status::OutOfRange
                } else {
                    self.synth = SynthConfig {
                        bus,
                        address,
                        xtal_hz,
                    };
                    self.retune(true);
                    if self.synth_ok {
                        Status::Ok
                    } else {
                        Status::Hardware
                    }
                }
            }
        };
        if !matches!(
            status,
            Status::OutOfRange | Status::Refused | Status::BadLength
        ) {
            self.seq = self.seq.wrapping_add(1);
        }
        status
    }

    fn set_mode(&mut self, mode: Mode) {
        self.state = self.state.with_mode(mode);
        self.rx.set_mode(mode);
        self.rx.set_bandwidth_hz(mode.bandwidth_hz());
        self.tx.set_mode(mode);
        self.tx.set_bandwidth_hz(mode.bandwidth_hz());
        if !self.is_cw() {
            self.text.abort();
            self.api_key = false;
            self.update_keying(0);
        }
        self.retune(false);
    }

    fn set_ptt(&mut self, on: bool) -> api::Status {
        if on && self.state.band().is_none() {
            return api::Status::Refused;
        }
        if on && !self.ptt {
            if self.txc.state() == TxState::Inhibited {
                // Tripped on SWR with PTT held: it must be released first.
                return api::Status::Refused;
            }
            self.swr_trips_at_ptt = self.txc.swr_trip_count();
        }
        self.ptt = on;
        self.update_keying(0);
        api::Status::Ok
    }

    /// Recomputes the key and the transmit request after `elapsed_ms`.
    fn update_keying(&mut self, elapsed_ms: u32) {
        let paddle = self.paddle_keyer.is_key_down();
        let keyed = self.is_cw() && (self.api_key || self.text.key_down() || paddle);
        if keyed {
            self.cw_hang_ms = CW_HANG_MS;
        } else {
            self.cw_hang_ms = self.cw_hang_ms.saturating_sub(elapsed_ms);
        }
        let busy = keyed || !self.text.is_idle() || !self.paddle_keyer.is_idle();
        self.txc
            .set_ptt(self.ptt || (self.is_cw() && (busy || self.cw_hang_ms > 0)));

        // The carrier follows the key only while the PA is on.
        let key = keyed && self.txc.state() == TxState::Tx;
        if key != self.key_down {
            self.key_down = key;
            self.hw.set_key(key);
            self.seq = self.seq.wrapping_add(1);
        }

        let want_clock = busy || self.cw_hang_ms > 0;
        if want_clock != self.clock_running {
            self.clock_running = want_clock;
            self.hw.keyer_clock(want_clock);
        }
    }

    /// A paddle changed: starts the keyer clock so the paddles are read.
    pub fn paddle_edge(&mut self) {
        if self.is_cw() && !self.clock_running {
            self.clock_running = true;
            self.hw.keyer_clock(true);
        }
    }

    /// Advances time to `now_ms` (the node's millisecond clock, wrapping):
    /// the keyers, the T/R sequence, SWR protection and the periodic
    /// publications. Called from the payload's tick and from the keyer
    /// clock's alarms; a step is at most 100 ms.
    pub fn poll(&mut self, now_ms: u32) {
        let elapsed = match self.last_poll_ms {
            Some(last) => now_ms.wrapping_sub(last).min(MAX_STEP_MS),
            None => 0,
        };
        self.last_poll_ms = Some(now_ms);
        self.now_ms = now_ms;

        self.step_keyers(elapsed);
        self.step_transmitter(elapsed);
        // The key may follow the transmit state reached just now.
        self.update_keying(0);
        self.step_reports(elapsed);
    }

    fn step_keyers(&mut self, elapsed_ms: u32) {
        if !self.is_cw() {
            return;
        }
        let paddles = self.hw.read_paddles();
        for _ in 0..elapsed_ms {
            self.text.step_ms();
            if let Some(state) = paddles {
                self.paddle_keyer.process(state);
            }
            self.update_keying(1);
        }
    }

    fn step_transmitter(&mut self, elapsed_ms: u32) {
        let before = self.txc.state();
        match self.txc.update(elapsed_ms.saturating_mul(1000)) {
            TxAction::EnableTrRelay => {
                self.hw.set_transmit(true);
                self.retune(false);
            }
            TxAction::EnablePa => {
                self.set_pa(Some(self.txc.actual_power()));
            }
            TxAction::SetPower(power) => {
                if self.pa_power != Some(power.as_percent()) {
                    self.set_pa(Some(power));
                }
            }
            TxAction::DisablePa => {
                self.set_pa(None);
            }
            TxAction::DisableTrRelay => {
                self.hw.set_transmit(false);
                self.tx.reset();
                self.retune(false);
            }
            TxAction::None => {}
        }

        self.swr_age_ms = self.swr_age_ms.saturating_add(elapsed_ms);
        if self.txc.state() == TxState::Tx && self.swr_age_ms >= SWR_PERIOD_MS {
            self.swr_age_ms = 0;
            let reading = self.hw.read_swr();
            self.swr = reading.filter(|r| r.forward >= MIN_FORWARD_RAW);
            if let Some(reading) = self.swr {
                self.txc.update_swr(reading);
                if self.txc.state() == TxState::Inhibited {
                    // Above 5:1 the controller stops at once: drop the PA
                    // and go back to receive without the usual sequence.
                    self.set_pa(None);
                    self.hw.set_transmit(false);
                    self.tx.reset();
                    self.retune(false);
                }
            }
        }
        if self.txc.state() != before {
            self.seq = self.seq.wrapping_add(1);
        }
    }

    fn set_pa(&mut self, power: Option<PowerLevel>) {
        if power.is_none() && self.key_down {
            self.key_down = false;
            self.hw.set_key(false);
        }
        self.pa_power = power.map(PowerLevel::as_percent);
        self.hw.set_pa(power);
    }

    fn step_reports(&mut self, elapsed_ms: u32) {
        self.second_age_ms += elapsed_ms;
        if self.second_age_ms >= 1000 {
            self.second_age_ms -= 1000;
            self.txc.tick_timeout();
        }
        self.status_age_ms += elapsed_ms;
        if self.published_seq != Some(self.seq) || self.status_age_ms >= STATUS_PERIOD_MS {
            self.status_age_ms = 0;
            self.published_seq = Some(self.seq);
            let mut record = [0u8; api::State::LEN];
            if let Ok(n) = self.state().encode(&mut record) {
                self.publish_record(api::keys::STATUS, record.get(..n).unwrap_or(&[]));
            }
        }
        self.meter_age_ms += elapsed_ms;
        if self.meter_age_ms >= METER_PERIOD_MS {
            self.meter_age_ms = 0;
            let mut record = [0u8; api::Meters::LEN];
            if let Ok(n) = self.meters().encode(&mut record) {
                self.publish_record(api::keys::METER, record.get(..n).unwrap_or(&[]));
            }
        }
    }

    fn publish_record(&mut self, key: &str, record: &[u8]) {
        let mut message = [0u8; api::State::LEN + 1];
        if let Ok(len) = api::encode_publication(record, &mut message) {
            self.publisher
                .publish(key, message.get(..len).unwrap_or(&[]));
        }
    }

    fn live(&self, last: Option<u32>) -> bool {
        last.is_some_and(|at| self.now_ms.wrapping_sub(at) <= LIVE_MS)
    }

    /// The state record.
    pub fn state(&self) -> api::State {
        let mut flags = 0u16;
        let mut set = |bit: u16, on: bool| {
            if on {
                flags |= bit;
            }
        };
        set(api::flags::PTT, self.ptt);
        set(api::flags::KEY_DOWN, self.key_down);
        set(api::flags::SYNTH, self.synth_ok);
        set(api::flags::IQ_LIVE, self.live(self.last_iq_ms));
        set(
            api::flags::SWR_TRIP,
            self.txc.swr_trip_count() > self.swr_trips_at_ptt,
        );
        set(
            api::flags::RIT,
            self.state.rx_frequency() != self.state.frequency(),
        );
        set(api::flags::TX_AUDIO_LIVE, self.live(self.last_tx_audio_ms));
        set(api::flags::AUDIO_BOUND, self.out.audio.is_some());
        set(api::flags::TX_IQ_BOUND, self.out.tx_iq.is_some());
        set(api::flags::SPECTRUM_BOUND, self.out.spectrum.is_some());
        set(api::flags::FRONT_END, self.hw.has_front_end());
        let rit = i64::from(self.state.rx_frequency().as_hz())
            - i64::from(self.state.frequency().as_hz());
        api::State {
            mode: mode_to_api(self.state.mode()),
            band: band_to_api(self.state.band()),
            tx_state: tx_state_to_api(self.txc.state()),
            agc: agc_to_api(self.state.agc_mode()),
            frequency_hz: self.state.frequency().as_hz(),
            lo_hz: self.lo_hz,
            bandwidth_hz: u16::try_from(self.rx.bandwidth_hz()).unwrap_or(u16::MAX),
            cw_pitch_hz: self.rx.cw_pitch_hz(),
            volume: self.volume,
            power: self.state.power().as_percent(),
            actual_power: self.txc.actual_power().as_percent(),
            keyer_mode: self.keyer_mode,
            keyer_wpm: self.keyer_wpm,
            spectrum_fps: self.spectrum_fps,
            flags,
            rit_hz: i16::try_from(rit).unwrap_or(0),
            cw_pending: u16::try_from(self.text.pending()).unwrap_or(u16::MAX),
            sample_rate_hz: if self.iq_batches == 0 {
                0
            } else {
                self.rx.sample_rate()
            },
            seq: self.seq,
        }
    }

    /// The meter record; clears the peak and clip indications.
    pub fn meters(&mut self) -> api::Meters {
        let smeter = self.rx.smeter();
        let peak = self.rx.take_peak();
        let mut flags = 0u8;
        if peak >= 0.999 {
            flags |= api::meter_flags::AUDIO_CLIP;
        }
        if core::mem::take(&mut self.iq_clip) {
            flags |= api::meter_flags::IQ_CLIP;
        }
        let transmitting = self.txc.state() == TxState::Tx;
        let (swr_x100, forward_raw, reflected_raw) = match self.swr {
            Some(reading) if transmitting => {
                flags |= api::meter_flags::SWR_VALID;
                let swr = (reading.swr_ratio() * 100.0).clamp(100.0, 9999.0);
                (swr as u16, reading.forward, reading.reflected)
            }
            _ => (0, 0, 0),
        };
        api::Meters {
            s_units: smeter.s_units(),
            db_over_s9: smeter.db_over_s9(),
            flags,
            reserved: 0,
            signal_dbfs_x10: (self.rx.signal_dbfs() * 10.0) as i16,
            agc_gain_db_x10: (self.rx.agc_gain_db() * 10.0) as i16,
            swr_x100,
            forward_raw,
            reflected_raw,
            audio_peak: (peak * 32767.0) as u16,
            iq_batches: self.iq_batches,
            iq_lost: self.iq_lost,
            audio_batches: self.audio_batches,
            dropped: self.dropped,
        }
    }

    /// The info record.
    pub fn info(&self) -> api::Info {
        let mut name = [0u8; 16];
        let text = b"sdr-transceiver";
        if let Some(dst) = name.get_mut(..text.len()) {
            dst.copy_from_slice(text);
        }
        api::Info {
            version: VERSION,
            spectrum_bins: FFT_SIZE as u8,
            modes: 0x3F,
            max_cw_text: api::MAX_CW_TEXT as u8,
            max_command: 17,
            min_frequency_hz: Frequency::MIN_HZ,
            max_frequency_hz: Frequency::MAX_HZ,
            name,
        }
    }

    /// Answers a request on served key number `key` (an index into
    /// [`api::keys::SERVED`]) into `reply`; the reply's length.
    pub fn request(
        &mut self,
        key: usize,
        body: &[u8],
        reply: &mut [u8],
    ) -> Result<usize, HandlerError> {
        let too_small = |_| HandlerError::BufferTooSmall;
        let version_ok = body.first().is_none_or(|v| *v == api::API_VERSION);
        let mut record = [0u8; api::State::LEN];
        let (status, len) = match key {
            0..=2 if !version_ok => (api::Status::BadVersion, 0),
            0 => (
                api::Status::Ok,
                self.info().encode(&mut record).map_err(too_small)?,
            ),
            1 => (
                api::Status::Ok,
                self.state().encode(&mut record).map_err(too_small)?,
            ),
            2 => (
                api::Status::Ok,
                self.meters().encode(&mut record).map_err(too_small)?,
            ),
            3 => match api::Command::decode(body) {
                Ok(command) => match self.apply(command) {
                    api::Status::Ok => (
                        api::Status::Ok,
                        self.state().encode(&mut record).map_err(too_small)?,
                    ),
                    refused => (refused, 0),
                },
                Err(status) => (status, 0),
            },
            4 => return Ok(self.cat(body, reply)),
            _ => return Err(HandlerError::NotFound),
        };
        api::encode_reply(status, record.get(..len).unwrap_or(&[]), reply).map_err(too_small)
    }

    /// Runs TS-480 CAT text and writes the responses into `reply`; the
    /// length written. A command that is not understood answers `?;`.
    pub fn cat(&mut self, text: &[u8], reply: &mut [u8]) -> usize {
        let mut at = 0;
        let mut put = |bytes: &[u8]| {
            if let Some(dst) = reply.get_mut(at..at + bytes.len()) {
                dst.copy_from_slice(bytes);
                at += bytes.len();
            }
        };
        for byte in text {
            let command = self.cat.feed(*byte);
            let mut response = CatResponse::new();
            match command {
                Some(CatCommand::ReadFrequency(vfo_b)) => {
                    response.frequency(self.state.frequency(), vfo_b);
                }
                Some(CatCommand::SetFrequency(f, false)) => {
                    if self.apply(api::Command::Frequency(f.as_hz())) != api::Status::Ok {
                        put(b"?;");
                    }
                }
                Some(CatCommand::ReadMode) => response.mode(self.state.mode()),
                Some(CatCommand::SetMode(mode)) => {
                    self.apply(api::Command::Mode(mode_to_api(mode)));
                }
                Some(CatCommand::ReadStatus) => response.status(
                    self.state.frequency(),
                    self.state.mode(),
                    self.txc.is_transmitting(),
                ),
                Some(CatCommand::ReadId) => response.id(),
                Some(CatCommand::Transmit(on)) => {
                    if self.apply(api::Command::Ptt(on)) != api::Status::Ok {
                        put(b"?;");
                    }
                }
                Some(CatCommand::ReadPower) => response.power(self.state.power()),
                Some(CatCommand::SetPower(power)) => {
                    self.apply(api::Command::Power(power.as_percent()));
                }
                Some(_) => put(b"?;"),
                None if *byte == b';' => put(b"?;"),
                None => {}
            }
            put(response.as_bytes());
        }
        at
    }

    /// A batch on the `iq` channel: interleaved I and Q, `i16`, at any
    /// rate. Publishes one audio batch of as many samples, and the
    /// spectrum frames that come due. While transmitting the audio is
    /// silence.
    pub fn on_iq(&mut self, message: &[u8]) {
        let batch = match samples::decode(message) {
            Ok(batch) if batch.header.format == SampleFormat::I16 && batch.header.channels == 2 => {
                batch
            }
            _ => {
                self.dropped = self.dropped.wrapping_add(1);
                return;
            }
        };
        let header = batch.header;
        self.set_rx_rate(header.rate_hz);
        if let Some(expected) = self.iq_next
            && header.first_index > expected
        {
            let lost = u32::try_from(header.first_index - expected).unwrap_or(u32::MAX);
            self.iq_lost = self.iq_lost.saturating_add(lost);
        }
        self.iq_next = Some(header.next_index());
        self.last_iq_ms = Some(self.now_ms);
        self.iq_batches = self.iq_batches.wrapping_add(1);

        let receiving = !self.tx_active() && self.txc.state() != TxState::SwitchingToRx;
        let mut audio = [0i16; MAX_PAIRS];
        let mut count = 0usize;
        let mut values = batch.i16_values();
        while let (Some(i), Some(q)) = (values.next(), values.next()) {
            let Some(slot) = audio.get_mut(count) else {
                break;
            };
            if i == i16::MIN || i == i16::MAX || q == i16::MIN || q == i16::MAX {
                self.iq_clip = true;
            }
            let iq = IqSample::new(f32::from(i) * I16_SCALE, f32::from(q) * I16_SCALE);
            if receiving {
                *slot = to_i16(self.rx.process(iq));
                if self.spectrum.push(iq) {
                    self.publish_spectrum(false);
                }
            }
            count += 1;
        }
        if count == 0 || self.out.audio.is_none() {
            return;
        }
        let out_header = BatchHeader {
            kind: SensorKind::Microphone,
            format: SampleFormat::I16,
            channels: 1,
            rate_hz: header.rate_hz,
            first_index: self.audio_index,
            timestamp_us: header.timestamp_us,
            count: count as u16,
            range: 0,
            scale: 0,
        };
        self.audio_index += count as u64;
        let mut out = [0u8; MAX_BATCH];
        let sent =
            match samples::encode_i16(&out_header, audio.get(..count).unwrap_or(&[]), &mut out) {
                Ok(len) => send(&mut self.out.audio, out.get(..len).unwrap_or(&[])),
                Err(_) => false,
            };
        if sent {
            self.audio_batches = self.audio_batches.wrapping_add(1);
        } else {
            self.dropped = self.dropped.wrapping_add(1);
        }
    }

    /// A batch on the `tx_audio` channel: mono `i16` at any rate. While
    /// the transmitter is on, publishes the baseband I/Q for it on
    /// `tx_iq` (at most [`MAX_PAIRS`] pairs a message, so one audio batch
    /// may become two); otherwise the audio is discarded. In CW the batch
    /// only clocks the keyed carrier's envelope.
    pub fn on_tx_audio(&mut self, message: &[u8]) {
        let batch = match samples::decode(message) {
            Ok(batch) if batch.header.format == SampleFormat::I16 && batch.header.channels == 1 => {
                batch
            }
            _ => {
                self.dropped = self.dropped.wrapping_add(1);
                return;
            }
        };
        let header = batch.header;
        self.set_tx_rate(header.rate_hz);
        self.last_tx_audio_ms = Some(self.now_ms);
        if self.txc.state() != TxState::Tx {
            return;
        }
        let mut pairs = [0i16; 2 * MAX_PAIRS];
        let mut filled = 0usize;
        let mut sent_units = 0u64;
        for sample in batch.i16_values() {
            let iq = self
                .tx
                .process(f32::from(sample) * I16_SCALE, self.key_down);
            if self.spectrum.push(iq) {
                self.publish_spectrum(true);
            }
            if let Some(pair) = pairs.get_mut(2 * filled..2 * filled + 2) {
                pair[0] = to_i16(iq.i.clamp(-1.0, 1.0));
                pair[1] = to_i16(iq.q.clamp(-1.0, 1.0));
                filled += 1;
            }
            if filled == MAX_PAIRS {
                self.publish_tx_iq(&header, sent_units, pairs.get(..2 * filled).unwrap_or(&[]));
                sent_units += filled as u64;
                filled = 0;
            }
        }
        if filled > 0 {
            self.publish_tx_iq(&header, sent_units, pairs.get(..2 * filled).unwrap_or(&[]));
        }
    }

    fn publish_tx_iq(&mut self, source: &BatchHeader, offset: u64, pairs: &[i16]) {
        let count = pairs.len() / 2;
        let header = BatchHeader {
            kind: SensorKind::Microphone,
            format: SampleFormat::I16,
            channels: 2,
            rate_hz: source.rate_hz,
            first_index: self.tx_index,
            timestamp_us: source.timestamp_us + offset * 1_000_000 / u64::from(source.rate_hz),
            count: count as u16,
            range: 0,
            scale: 0,
        };
        self.tx_index += count as u64;
        let mut out = [0u8; MAX_BATCH];
        let sent = match samples::encode_i16(&header, pairs, &mut out) {
            Ok(len) => send(&mut self.out.tx_iq, out.get(..len).unwrap_or(&[])),
            Err(_) => false,
        };
        if !sent {
            self.dropped = self.dropped.wrapping_add(1);
        }
    }

    fn publish_spectrum(&mut self, transmitting: bool) {
        let mut bins = [0u8; FFT_SIZE];
        if !self.spectrum.frame(&mut bins) || self.out.spectrum.is_none() {
            return;
        }
        let header = api::SpectrumHeader {
            flags: u8::from(transmitting),
            bins: FFT_SIZE as u8,
            center_hz: self.lo_hz,
            span_hz: if transmitting {
                self.tx.sample_rate()
            } else {
                self.rx.sample_rate()
            },
            seq: self.spectrum_seq,
        };
        self.spectrum_seq = self.spectrum_seq.wrapping_add(1);
        let mut message = [0u8; api::SpectrumHeader::LEN + FFT_SIZE];
        if let Ok(at) = header.encode(&mut message)
            && let Some(dst) = message.get_mut(at..at + FFT_SIZE)
        {
            dst.copy_from_slice(&bins);
            if !send(&mut self.out.spectrum, &message) {
                self.dropped = self.dropped.wrapping_add(1);
            }
        }
    }
}

#[cfg(test)]
#[path = "radio_tests.rs"]
mod tests;
