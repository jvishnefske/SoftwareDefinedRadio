//! Fuzz the control API codec in `sdr_api`: request bodies on the `set`
//! key (`Command::decode`), the `State`, `Meters` and `Info` records,
//! spectrum messages, replies and publications. All of it arrives from
//! the network.
//!
//! Oracles: no panic; whatever decodes re-encodes to the bytes it was
//! read from (records ignore bytes after their `LEN`, so the comparison
//! is against that prefix).
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use sdr_api::{
    Command, Info, Meters, SpectrumHeader, State, decode_publication, decode_reply,
    encode_publication, encode_reply,
};

fuzz_target!(|data: &[u8]| {
    let Some((&selector, body)) = data.split_first() else {
        return;
    };
    let mut out = [0u8; 512];
    match selector % 7 {
        0 => {
            if let Ok(command) = Command::decode(body) {
                let n = command.encode(&mut out).expect("a decoded command encodes");
                assert_eq!(&out[..n], &body[..n], "{command:?}");
                assert_eq!(Command::decode(&out[..n]), Ok(command));
            }
        }
        1 => {
            if let Ok(state) = State::decode(body) {
                let n = state.encode(&mut out).expect("a decoded state encodes");
                assert_eq!(n, State::LEN);
                assert_eq!(&out[..n], &body[..n]);
            }
        }
        2 => {
            if let Ok(meters) = Meters::decode(body) {
                let n = meters.encode(&mut out).expect("decoded meters encode");
                assert_eq!(n, Meters::LEN);
                assert_eq!(&out[..n], &body[..n]);
            }
        }
        3 => {
            if let Ok(info) = Info::decode(body) {
                let n = info.encode(&mut out).expect("a decoded info encodes");
                assert_eq!(n, Info::LEN);
                assert_eq!(&out[..n], &body[..n]);
                let _ = info.name();
            }
        }
        4 => {
            if let Ok((header, bins)) = SpectrumHeader::decode(body) {
                assert_eq!(bins.len(), usize::from(header.bins));
                let n = header.encode(&mut out).expect("a decoded header encodes");
                assert_eq!(n, SpectrumHeader::LEN);
                // Byte 3 is reserved and written as zero.
                assert_eq!(&out[..3], &body[..3]);
                assert_eq!(&out[4..n], &body[4..n]);
            }
        }
        5 => {
            if let Ok((status, record)) = decode_reply(body)
                && let Ok(n) = encode_reply(status, record, &mut out)
            {
                assert_eq!(&out[..n], body);
            }
        }
        _ => {
            if let Ok(record) = decode_publication(body)
                && let Ok(n) = encode_publication(record, &mut out)
            {
                assert_eq!(&out[..n], body);
            }
        }
    }
});
