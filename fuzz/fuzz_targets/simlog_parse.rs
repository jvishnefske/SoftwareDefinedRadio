//! Fuzz `sdr_tools::simlog::parse`, which reads `payload-sim`'s output
//! line by line for `scripts/sim-check.sh`.
//!
//! Oracles: no panic; a parsed line, printed the way `payload-sim`
//! prints it (time, verb, key, lowercase hex), parses back to the same
//! message; a reply's hex is exactly the hex digits that were read.
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use sdr_tools::simlog::{Message, parse};
use std::fmt::Write;

fn hex(data: &[u8]) -> String {
    let mut s = String::new();
    for b in data {
        write!(s, "{b:02x}").unwrap();
    }
    s
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = core::str::from_utf8(data) else {
        return;
    };
    for line in text.lines() {
        let Some(message) = parse(line) else {
            continue;
        };
        if message.reply && !message.data.is_empty() {
            // The body is the last field: exactly two hex digits per byte.
            assert!(
                line.to_ascii_lowercase().ends_with(&hex(&message.data)),
                "reply bytes {:?} not read from hex digits in {line:?}",
                message.data
            );
        }
        if message.key.is_empty() || message.key.contains(' ') {
            continue;
        }
        let body = match (message.reply, message.data.is_empty()) {
            (true, true) => "-".to_string(),
            (true, false) => hex(&message.data),
            (false, _) => format!("0x{}", hex(&message.data)),
        };
        let verb = if message.reply { "reply" } else { "publish" };
        let printed = format!("[{:5} ms] {verb} {} {body}", message.time_ms, message.key);
        let again: Message = parse(&printed).unwrap_or_else(|| panic!("{printed:?} did not parse"));
        assert_eq!(again, message, "{printed:?}");
    }
});
