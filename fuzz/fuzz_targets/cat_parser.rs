//! Fuzz `sdr_radio_core::protocol::CatParser`, the Kenwood/TS-480 CAT
//! parser behind the payload's `cat` key and the firmware's serial port:
//! arbitrary bytes, fed one at a time, must never panic.
//!
//! Oracle: a set command the parser accepts, written back by
//! `CatResponse` (the radio's own answer format) and parsed again, is the
//! same command.
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use sdr_radio_core::protocol::{CatCommand, CatParser, CatResponse};

fn reparse(text: &[u8]) -> Option<CatCommand> {
    let mut parser = CatParser::new();
    let mut last = None;
    for byte in text {
        if let Some(command) = parser.feed(*byte) {
            last = Some(command);
        }
    }
    last
}

fuzz_target!(|data: &[u8]| {
    let mut parser = CatParser::new();
    for byte in data {
        let Some(command) = parser.feed(*byte) else {
            continue;
        };
        let mut response = CatResponse::new();
        match command {
            CatCommand::SetFrequency(freq, vfo_b) => {
                response.frequency(freq, vfo_b);
                match reparse(response.as_bytes()) {
                    Some(CatCommand::SetFrequency(again, b)) => {
                        assert!(again == freq && b == vfo_b, "{:?}", response.as_str());
                    }
                    other => panic!("{:?} parsed as {other:?}", response.as_str()),
                }
            }
            CatCommand::SetMode(mode) => {
                response.mode(mode);
                match reparse(response.as_bytes()) {
                    Some(CatCommand::SetMode(again)) => assert_eq!(again, mode),
                    other => panic!("{:?} parsed as {other:?}", response.as_str()),
                }
            }
            CatCommand::SetPower(power) => {
                response.power(power);
                match reparse(response.as_bytes()) {
                    Some(CatCommand::SetPower(again)) => assert_eq!(again, power),
                    other => panic!("{:?} parsed as {other:?}", response.as_str()),
                }
            }
            _ => {}
        }
    }
});
