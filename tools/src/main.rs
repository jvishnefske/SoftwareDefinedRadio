//! `sdr-tools`: binding records for `payload-sim` and analysis of its
//! output.
//!
//! ```text
//! sdr-tools bind <image.wasm> <out.bin> CHANNEL=KEY...
//! payload-sim ... | sdr-tools analyze --key KEY [--from-ms A] [--to-ms B]
//!     [--min-hz M] [--expect-hz F] [--tol-hz T] [--min-snr-db S]
//!     [--max-lost N] [--min-batches N]
//! payload-sim ... | sdr-tools decode [--spectrum-key KEY]
//! ```
//!
//! `analyze` puts the sample batches published on `KEY` back together and
//! prints their count, rate, lost samples and strongest tone; with the
//! `--expect` and limit options it exits 1 when the stream does not meet
//! them. `decode` prints the control API's replies and publications
//! (`app/sdr/...`) and spectrum frames as text.

use std::io::BufRead;
use std::process::ExitCode;

use sdr_api as api;
use sdr_tools::analysis::{Stream, strongest_tone};
use sdr_tools::{binding, simlog};

const USAGE: &str = "usage: sdr-tools bind <image.wasm> <out.bin> CHANNEL=KEY...\n       \
                     sdr-tools analyze --key KEY [--from-ms A] [--to-ms B] [--min-hz M]\n                \
                     [--expect-hz F] [--tol-hz T] [--min-snr-db S] [--max-lost N] [--min-batches N]\n       \
                     sdr-tools decode [--spectrum-key KEY]";

/// `--name value` options as numbers.
fn option(args: &[String], name: &str) -> Result<Option<f64>, String> {
    match args.iter().position(|a| a == name) {
        None => Ok(None),
        Some(i) => args
            .get(i + 1)
            .and_then(|v| v.parse().ok())
            .map(Some)
            .ok_or_else(|| format!("{name} needs a number")),
    }
}

fn text_option(args: &[String], name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1).cloned()
}

fn bind(args: &[String]) -> Result<(), String> {
    let [image, out, specs @ ..] = args else {
        return Err(USAGE.to_string());
    };
    let bytes = std::fs::read(image).map_err(|e| format!("{image}: {e}"))?;
    let record = binding::record(&bytes, 1, specs)?;
    std::fs::write(out, &record).map_err(|e| format!("{out}: {e}"))?;
    println!("{out}: {} bytes, {} channels", record.len(), specs.len());
    Ok(())
}

fn analyze(args: &[String]) -> Result<bool, String> {
    let key = text_option(args, "--key").ok_or("analyze needs --key")?;
    let from = option(args, "--from-ms")?.unwrap_or(0.0) as u64;
    let to = option(args, "--to-ms")?.map_or(u64::MAX, |v| v as u64);
    let min_hz = option(args, "--min-hz")?.unwrap_or(50.0);
    let mut stream = Stream::default();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if let Some(m) = simlog::parse(&line) {
            if !m.reply && m.key == key && (from..to).contains(&m.time_ms) {
                stream.push(&m.data);
            }
        }
    }
    let complex = stream.channels == 2;
    println!(
        "{key}: {} batches, {} samples at {} Hz, {} channel(s), {} lost, {} malformed",
        stream.batches,
        stream.samples.len(),
        stream.rate_hz,
        stream.channels,
        stream.lost,
        stream.malformed
    );
    let mut ok = true;
    let mut check = |what: &str, pass: bool| {
        if !pass {
            println!("FAIL: {what}");
            ok = false;
        }
    };
    if let Some(n) = option(args, "--min-batches")? {
        check("too few batches", stream.batches as f64 >= n);
    }
    if let Some(n) = option(args, "--max-lost")? {
        check("too many lost samples", stream.lost as f64 <= n);
    }
    match strongest_tone(&stream.samples, stream.rate_hz, complex, min_hz) {
        Some(tone) => {
            println!(
                "{key}: strongest tone {:+.0} Hz at {:.1} dBFS, SNR {:.1} dB",
                tone.freq_hz, tone.level_dbfs, tone.snr_db
            );
            if let Some(f) = option(args, "--expect-hz")? {
                let tol = option(args, "--tol-hz")?.unwrap_or(2.0);
                check("tone frequency", (tone.freq_hz - f).abs() <= tol);
            }
            if let Some(s) = option(args, "--min-snr-db")? {
                check("SNR", tone.snr_db >= s);
            }
        }
        None => {
            println!("{key}: too few samples for a tone");
            check(
                "no samples",
                option(args, "--expect-hz")?.is_none() && option(args, "--min-snr-db")?.is_none(),
            );
        }
    }
    Ok(ok)
}

fn describe_state(s: &api::State) -> String {
    format!(
        "mode {:?} freq {} Hz lo {} Hz bw {} Hz agc {:?} vol {} tx {:?} power {}/{} keyer {:?} {} wpm \
         pitch {} rit {} spectrum {} fps rate {} Hz flags {:#06x} seq {}",
        s.mode,
        s.frequency_hz,
        s.lo_hz,
        s.bandwidth_hz,
        s.agc,
        s.volume,
        s.tx_state,
        s.actual_power,
        s.power,
        s.keyer_mode,
        s.keyer_wpm,
        s.cw_pitch_hz,
        s.rit_hz,
        s.spectrum_fps,
        s.sample_rate_hz,
        s.flags,
        s.seq
    )
}

fn describe_meters(m: &api::Meters) -> String {
    format!(
        "S{}+{} signal {:.1} dBFS agc {:.1} dB swr {:.2} fwd {} ref {} peak {} iq {} lost {} audio {} dropped {} flags {:#04x}",
        m.s_units,
        m.db_over_s9,
        f64::from(m.signal_dbfs_x10) / 10.0,
        f64::from(m.agc_gain_db_x10) / 10.0,
        f64::from(m.swr_x100) / 100.0,
        m.forward_raw,
        m.reflected_raw,
        m.audio_peak,
        m.iq_batches,
        m.iq_lost,
        m.audio_batches,
        m.dropped,
        m.flags
    )
}

fn describe(m: &simlog::Message, spectrum_key: Option<&str>) -> Option<String> {
    if Some(m.key.as_str()) == spectrum_key {
        let (h, bins) = api::SpectrumHeader::decode(&m.data).ok()?;
        let (peak, value) = bins.iter().enumerate().max_by_key(|(_, v)| **v)?;
        let offset =
            (peak as i64 - i64::from(h.bins) / 2) * i64::from(h.span_hz) / i64::from(h.bins);
        return Some(format!(
            "spectrum #{} centre {} Hz span {} Hz: peak bin {} ({:+} Hz) {:.1} dBFS{}",
            h.seq,
            h.center_hz,
            h.span_hz,
            peak,
            offset,
            -127.5 + f64::from(*value) / 2.0,
            if h.flags & 1 != 0 { " (tx)" } else { "" }
        ));
    }
    if m.key == api::keys::CAT && m.reply {
        return Some(format!("cat {:?}", String::from_utf8_lossy(&m.data)));
    }
    let (status, record) = if m.reply {
        api::decode_reply(&m.data).ok()?
    } else {
        (api::Status::Ok, api::decode_publication(&m.data).ok()?)
    };
    if status != api::Status::Ok {
        return Some(format!("{status:?}"));
    }
    match m.key.as_str() {
        api::keys::INFO => api::Info::decode(record).ok().map(|i| {
            format!(
                "{} {}.{}.{} modes {:#04x} {}-{} Hz",
                i.name(),
                i.version[0],
                i.version[1],
                i.version[2],
                i.modes,
                i.min_frequency_hz,
                i.max_frequency_hz
            )
        }),
        api::keys::STATE | api::keys::SET | api::keys::STATUS => {
            api::State::decode(record).ok().map(|s| describe_state(&s))
        }
        api::keys::METERS | api::keys::METER => api::Meters::decode(record)
            .ok()
            .map(|m| describe_meters(&m)),
        _ => None,
    }
}

fn decode(args: &[String]) {
    let spectrum_key = text_option(args, "--spectrum-key");
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if let Some(m) = simlog::parse(&line) {
            if let Some(text) = describe(&m, spectrum_key.as_deref()) {
                let verb = if m.reply { "reply" } else { "publish" };
                println!("[{:>6} ms] {verb} {} {text}", m.time_ms, m.key);
            }
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.split_first() {
        Some((cmd, rest)) if cmd == "bind" => bind(rest).map(|()| true),
        Some((cmd, rest)) if cmd == "analyze" => analyze(rest),
        Some((cmd, rest)) if cmd == "decode" => {
            decode(rest);
            Ok(true)
        }
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
