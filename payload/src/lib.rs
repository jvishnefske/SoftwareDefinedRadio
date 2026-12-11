//! The SDR transceiver as a middleware payload.
//!
//! A WebAssembly module for the middleware base firmware's runtime (and
//! `mw-posix-node`, and `payload-sim`): the radio's logic from
//! `sdr-radio-core`, controlled through served keys and fed through bound
//! channels.
//!
//! # Control
//!
//! The payload serves `app/sdr/info`, `app/sdr/state`, `app/sdr/meters`,
//! `app/sdr/set` and `app/sdr/cat` and publishes `app/sdr/status` and
//! `app/sdr/meter`. The messages are defined in the `sdr-api` crate and
//! described byte by byte in `docs/api.md`.
//!
//! # Streams
//!
//! Five channels, declared below and bound per node (`mwctl bind`):
//!
//! | channel    | direction | carries                                      |
//! |------------|-----------|----------------------------------------------|
//! | `iq`       | in        | baseband I/Q: sample batches, `i16`, 2 channels |
//! | `audio`    | out       | demodulated audio: batches, `i16`, 1 channel |
//! | `tx_audio` | in        | audio to transmit: batches, `i16`, 1 channel |
//! | `tx_iq`    | out       | exciter baseband: batches, `i16`, 2 channels |
//! | `spectrum` | out       | 64-bin spectrum frames                       |
//!
//! All are optional, so one image serves a complete radio, a DSP-only
//! node fed with recorded or remote I/Q, or a front-end node that only
//! controls the synthesizer and the T/R sequence.
//!
//! # Structure
//!
//! * [`radio`] — the application, plain logic, tested on the host;
//! * [`hardware`] — the front end as a trait; [`board`] implements it on
//!   the SDK's peripherals, [`si5351`] is the synthesizer driver;
//! * [`keying`] — Morse text on a millisecond clock;
//! * this file — the channel declarations and the glue to the SDK.
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod board;
pub mod hardware;
pub mod keying;
pub mod radio;
pub mod si5351;

use mw_payload::channel::Channel;
use mw_payload::serve::{self, HandlerError, Request, ServeSlot};
use mw_payload::{LogLine, Payload, Slot, irq};
use sdr_api::{channels, keys};

use board::{MwBoard, Pins};
use radio::{Outputs, Publisher, Radio};

mw_payload::channels! {
    iq: in samples(mic, i16, 8000..=48000) optional,
    audio: out samples(mic, i16, 8000..=48000) optional,
    tx_audio: in samples(mic, i16, 8000..=48000) optional,
    tx_iq: out samples(mic, i16, 8000..=48000) optional,
    spectrum: out bytes optional,
}

/// Period of the payload's tick, in ms.
pub const TICK_MS: u32 = 10;

/// Publishes status records on their keys.
#[derive(Debug, Default)]
pub struct KeyPublisher {
    /// Publications the node refused.
    pub refused: u32,
}

impl Publisher for KeyPublisher {
    fn publish(&mut self, key: &str, data: &[u8]) {
        if mw_payload::publish(key, data).is_err() {
            self.refused = self.refused.wrapping_add(1);
        }
    }
}

/// The payload: the radio, its input channels and its served keys.
pub struct App {
    radio: Radio<MwBoard, Channel, KeyPublisher>,
    iq: Option<Channel>,
    tx_audio: Option<Channel>,
    serves: [Option<ServeSlot>; keys::SERVED.len()],
}

fn log_pair(what: &str, name: &str, state: &str) {
    let mut line = LogLine::new();
    line.push_str("sdr: ")
        .push_str(what)
        .push_str(" ")
        .push_str(name)
        .push_str(" ")
        .push_str(state);
    line.log();
}

/// Opens channel `name`, logging whether the binding gave it a target.
fn open(name: &str) -> Option<Channel> {
    let channel = Channel::open(name).ok();
    log_pair(
        "channel",
        name,
        if channel.is_some() {
            "bound"
        } else {
            "unbound"
        },
    );
    channel
}

impl Payload for App {
    fn init() -> Self {
        let iq = open(channels::IQ);
        let tx_audio = open(channels::TX_AUDIO);
        let outputs = Outputs {
            audio: open(channels::AUDIO),
            tx_iq: open(channels::TX_IQ),
            spectrum: open(channels::SPECTRUM),
        };
        let board = MwBoard::open(Pins::DEFAULT);
        let found = board.found();
        log_pair(
            "front end",
            "t/r+pa+key",
            if found.front_end { "present" } else { "absent" },
        );
        let radio = Radio::new(board, outputs, KeyPublisher::default());
        log_pair(
            "synthesizer",
            "si5351",
            if radio.state().flags & sdr_api::flags::SYNTH != 0 {
                "programmed"
            } else {
                "absent"
            },
        );
        let serves = keys::SERVED.map(|key| {
            let slot = serve::serve(key).ok();
            if slot.is_none() {
                log_pair("serve", key, "refused");
            }
            slot
        });
        if mw_payload::set_tick(TICK_MS).is_err() {
            mw_payload::log("sdr: no tick");
        }
        mw_payload::log("sdr: started");
        App {
            radio,
            iq,
            tx_audio,
            serves,
        }
    }

    fn tick(&mut self, now_ms: u32) {
        self.radio.poll(now_ms);
    }

    fn on_message(&mut self, slot: Slot, data: &[u8]) {
        if self.iq.is_some_and(|c| c.is(slot)) {
            self.radio.on_iq(data);
        } else if self.tx_audio.is_some_and(|c| c.is(slot)) {
            self.radio.on_tx_audio(data);
        }
    }

    fn on_irq(&mut self, event: irq::Event) {
        if self.radio.hardware().is_keyer_alarm(&event) {
            self.radio.poll(mw_payload::now_ms());
        } else if self.radio.hardware().is_paddle_edge(&event) {
            self.radio.paddle_edge();
        }
    }

    fn on_request(
        &mut self,
        slot: ServeSlot,
        req: &Request<'_>,
        reply: &mut [u8],
    ) -> Result<usize, HandlerError> {
        let key = self
            .serves
            .iter()
            .position(|s| *s == Some(slot))
            .ok_or(HandlerError::NotFound)?;
        self.radio.request(key, req.body, reply)
    }
}

// The exports need a single-threaded wasm32 module; host builds only run
// the unit tests.
#[cfg(target_arch = "wasm32")]
mw_payload::payload!(App, serve);

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use mw_payload::channel::{DataKind, Direction};

    #[test]
    fn the_image_declares_the_five_documented_channels() {
        let declared: std::vec::Vec<_> = CHANNELS
            .iter()
            .map(|c| (c.name, c.dir, c.kind, c.required))
            .collect();
        assert_eq!(
            declared,
            [
                (channels::IQ, Direction::In, DataKind::Samples, false),
                (channels::AUDIO, Direction::Out, DataKind::Samples, false),
                (channels::TX_AUDIO, Direction::In, DataKind::Samples, false),
                (channels::TX_IQ, Direction::Out, DataKind::Samples, false),
                (channels::SPECTRUM, Direction::Out, DataKind::Bytes, false),
            ]
        );
        for c in CHANNELS.iter().filter(|c| c.kind == DataKind::Samples) {
            assert_eq!((c.rate_min, c.rate_max), (8000, 48_000));
        }
    }

    #[test]
    fn off_a_node_the_payload_still_starts_and_answers() {
        // Host stand-ins: no channel is bound, no peripheral opens.
        let mut app = App::init();
        assert!(app.iq.is_none() && app.serves.iter().all(Option::is_none));
        app.tick(10);
        app.on_irq(irq::Event::Timer {
            id: Pins::DEFAULT.keyer_timer,
            periods: 1,
            time_us: 0,
        });
        app.on_irq(irq::Event::Gpio {
            pin: Pins::DEFAULT.dit,
            high: false,
            time_us: 0,
        });
        let slot = Slot::from_raw(0).unwrap();
        app.on_message(slot, b"not a batch");
        let request = Request {
            body: &[],
            meta: serve::RequestMeta::NONE,
        };
        let mut reply = [0u8; 64];
        let serve_slot = ServeSlot::from_raw(0).unwrap();
        assert_eq!(
            app.on_request(serve_slot, &request, &mut reply),
            Err(HandlerError::NotFound)
        );
        let mut publisher = KeyPublisher::default();
        publisher.publish("app/sdr/status", &[1]);
        assert_eq!(publisher.refused, 1);
    }
}
