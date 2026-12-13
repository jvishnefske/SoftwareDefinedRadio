//! Fuzz the payload's request handler, `sdr_payload::radio::Radio::request`,
//! the way the middleware drives it: requests on the five served keys
//! (`info`, `state`, `meters`, `set`, `cat`) with arbitrary bodies, mixed
//! with clock ticks, against a front end that accepts everything.
//!
//! Oracles: no panic; every reply on keys 0–3 is a valid reply; an `Ok`
//! reply to `set` carries the radio's state, as the host tests check.
#![no_main]
#![forbid(unsafe_code)]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use mw_payload::AbiError;
use mw_payload::channel::Output;
use sdr_api::{self as api, Status};
use sdr_payload::hardware::{Hardware, HwError, SynthConfig};
use sdr_payload::radio::{Outputs, Publisher, Radio};
use sdr_radio_core::radio::keyer::PaddleState;
use sdr_radio_core::types::{PowerLevel, SwrReading};

/// A front end that does what it is told.
struct Bench;

impl Hardware for Bench {
    fn set_lo(&mut self, _synth: SynthConfig, lo_hz: u32) -> Result<u32, HwError> {
        Ok(lo_hz)
    }
    fn set_transmit(&mut self, _transmit: bool) {}
    fn set_pa(&mut self, _power: Option<PowerLevel>) {}
    fn set_key(&mut self, _down: bool) {}
    fn select_filter(&mut self, _lpf_index: u8) {}
    fn read_swr(&mut self) -> Option<SwrReading> {
        None
    }
    fn read_paddles(&mut self) -> Option<PaddleState> {
        None
    }
    fn keyer_clock(&mut self, _run: bool) {}
    fn has_front_end(&self) -> bool {
        true
    }
}

/// Outputs and publishers that accept and drop every message.
struct Sink;

impl Output for Sink {
    fn publish(&mut self, _data: &[u8]) -> Result<(), AbiError> {
        Ok(())
    }
}

impl Publisher for Sink {
    fn publish(&mut self, _key: &str, _data: &[u8]) {}
}

#[derive(Debug, Arbitrary)]
enum Op {
    Request {
        key: u8,
        body: Vec<u8>,
        reply_len: u8,
    },
    Tick {
        ms: u8,
    },
}

fuzz_target!(|ops: Vec<Op>| {
    let mut radio = Radio::new(
        Bench,
        Outputs {
            audio: Some(Sink),
            tx_iq: Some(Sink),
            spectrum: Some(Sink),
        },
        Sink,
    );
    let mut now = 0u32;
    for op in ops.into_iter().take(64) {
        match op {
            Op::Request {
                key,
                body,
                reply_len,
            } => {
                let key = usize::from(key % 6);
                let mut reply = vec![0u8; usize::from(reply_len)];
                let Ok(len) = radio.request(key, &body, &mut reply) else {
                    continue;
                };
                assert!(len <= reply.len());
                if key == 4 {
                    continue;
                }
                let (status, record) =
                    api::decode_reply(&reply[..len]).expect("a reply the API can read");
                if key == 3 && status == Status::Ok {
                    assert_eq!(api::State::decode(record), Ok(radio.state()));
                }
            }
            Op::Tick { ms } => {
                for _ in 0..ms {
                    now = now.wrapping_add(1);
                    radio.poll(now);
                }
            }
        }
    }
});
