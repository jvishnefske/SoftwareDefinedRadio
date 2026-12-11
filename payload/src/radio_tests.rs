//! Host tests of [`Radio`](super::Radio): the control API, the streams,
//! the transmit sequence and the keyers, against a recording front end.

extern crate std;

use std::string::String;
use std::vec::Vec;

use middleware::stream::samples::{self, BatchHeader, SampleFormat, SensorKind};
use mw_payload::AbiError;
use mw_payload::channel::Output;
use mw_payload::serve::HandlerError;
use sdr_api::{self as api, Command, Status, flags, meter_flags};
use sdr_radio_core::radio::keyer::PaddleState;
use sdr_radio_core::types::SwrReading;

use super::{MAX_PAIRS, Outputs, Publisher, Radio};
use crate::hardware::fake::{Call, FakeHardware};

/// A channel output that records, or refuses, every message.
#[derive(Default)]
struct Rec {
    messages: Vec<Vec<u8>>,
    refuse: bool,
}

impl Output for Rec {
    fn publish(&mut self, data: &[u8]) -> Result<(), AbiError> {
        if self.refuse {
            return Err(AbiError::Transport);
        }
        self.messages.push(data.to_vec());
        Ok(())
    }
}

#[derive(Default)]
struct Keys(Vec<(String, Vec<u8>)>);

impl Publisher for Keys {
    fn publish(&mut self, key: &str, data: &[u8]) {
        self.0.push((key.into(), data.to_vec()));
    }
}

type TestRadio = Radio<FakeHardware, Rec, Keys>;

fn radio() -> TestRadio {
    Radio::new(
        FakeHardware::new(),
        Outputs {
            audio: Some(Rec::default()),
            tx_iq: Some(Rec::default()),
            spectrum: Some(Rec::default()),
        },
        Keys::default(),
    )
}

fn set(radio: &mut TestRadio, command: Command<'_>) -> Status {
    let mut body = [0u8; 64];
    let n = command.encode(&mut body).unwrap();
    let mut reply = [0u8; 64];
    let len = radio.request(3, &body[..n], &mut reply).unwrap();
    let (status, record) = api::decode_reply(&reply[..len]).unwrap();
    if status == Status::Ok {
        assert_eq!(api::State::decode(record).unwrap(), radio.state());
    } else {
        assert!(record.is_empty());
    }
    status
}

/// Runs the clock from `from_ms` for `ms` milliseconds, one at a time.
fn run_ms(radio: &mut TestRadio, from_ms: u32, ms: u32) -> u32 {
    for t in from_ms..=from_ms + ms {
        radio.poll(t);
    }
    from_ms + ms
}

fn batch(first: u64, rate: u32, channels: u8, values: &[i16]) -> Vec<u8> {
    let header = BatchHeader {
        kind: SensorKind::Microphone,
        format: SampleFormat::I16,
        channels,
        rate_hz: rate,
        first_index: first,
        timestamp_us: first * 1_000_000 / u64::from(rate),
        count: (values.len() / usize::from(channels)) as u16,
        range: 0,
        scale: 0,
    };
    let mut out = [0u8; 512];
    let n = samples::encode_i16(&header, values, &mut out).unwrap();
    out[..n].to_vec()
}

/// I/Q batches of a complex tone at `freq_hz`, `amplitude` of full scale.
fn feed_tone(radio: &mut TestRadio, rate: u32, freq_hz: f64, amplitude: f64, batches: u64) {
    for b in 0..batches {
        let first = b * MAX_PAIRS as u64;
        let mut values = Vec::new();
        for k in 0..MAX_PAIRS as u64 {
            let phase = 2.0 * std::f64::consts::PI * freq_hz * (first + k) as f64 / f64::from(rate);
            values.push((amplitude * phase.cos() * 32767.0) as i16);
            values.push((amplitude * phase.sin() * 32767.0) as i16);
        }
        radio.on_iq(&batch(first, rate, 2, &values));
    }
}

/// The samples of the recorded batches, and their headers.
fn decode(messages: &[Vec<u8>]) -> (Vec<BatchHeader>, Vec<i16>) {
    let mut headers = Vec::new();
    let mut values = Vec::new();
    for m in messages {
        let b = samples::decode(m).unwrap();
        headers.push(b.header);
        values.extend(b.i16_values());
    }
    (headers, values)
}

/// Amplitude (of full scale) of the real signal `x` at `freq_hz`.
fn component(x: &[i16], freq_hz: f64, rate: u32) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (k, v) in x.iter().enumerate() {
        let p = 2.0 * std::f64::consts::PI * freq_hz * k as f64 / f64::from(rate);
        re += f64::from(*v) / 32768.0 * p.cos();
        im += f64::from(*v) / 32768.0 * p.sin();
    }
    2.0 * (re * re + im * im).sqrt() / x.len() as f64
}

/// Amplitude of the complex signal `pairs` (I, Q interleaved) at `freq_hz`.
fn complex_component(pairs: &[i16], freq_hz: f64, rate: u32) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (k, p) in pairs.as_chunks::<2>().0.iter().enumerate() {
        let a = -2.0 * std::f64::consts::PI * freq_hz * k as f64 / f64::from(rate);
        let (i, q) = (f64::from(p[0]) / 32768.0, f64::from(p[1]) / 32768.0);
        re += i * a.cos() - q * a.sin();
        im += i * a.sin() + q * a.cos();
    }
    (re * re + im * im).sqrt() / (pairs.len() / 2) as f64
}

fn audio(radio: &mut TestRadio) -> &mut Rec {
    radio.outputs().audio.as_mut().unwrap()
}

/// Presses PTT and runs the T/R sequence to transmit; the time reached.
fn key_up(radio: &mut TestRadio) -> u32 {
    assert_eq!(set(radio, Command::Ptt(true)), Status::Ok);
    let t = run_ms(radio, 0, 30);
    assert_eq!(radio.state().tx_state, api::TxState::Tx);
    t
}

#[test]
fn starts_on_40_m_usb_receiving_with_the_synthesizer_programmed() {
    let mut r = radio();
    let s = r.state();
    assert_eq!((s.frequency_hz, s.lo_hz), (7_074_000, 7_074_000));
    assert_eq!((s.mode, s.band), (api::Mode::Usb, api::Band::M40 as u8));
    assert_eq!(
        (s.tx_state, s.agc),
        (api::TxState::Rx, api::AgcMode::Medium)
    );
    assert_eq!(
        (s.bandwidth_hz, s.cw_pitch_hz, s.volume, s.power),
        (2700, 700, 100, 50)
    );
    assert_eq!((s.keyer_mode, s.keyer_wpm), (api::KeyerMode::IambicB, 20));
    assert_eq!(
        (s.sample_rate_hz, s.rit_hz, s.cw_pending, s.spectrum_fps),
        (0, 0, 0, 0)
    );
    let expected = flags::SYNTH
        | flags::FRONT_END
        | flags::AUDIO_BOUND
        | flags::TX_IQ_BOUND
        | flags::SPECTRUM_BOUND;
    assert_eq!(s.flags, expected);
    assert_eq!(r.hardware().calls, [Call::Lo(7_074_000), Call::Filter(1)]);
}

#[test]
fn read_keys_answer_versioned_records() {
    let mut r = radio();
    let mut reply = [0u8; 64];
    let n = r.request(0, &[], &mut reply).unwrap();
    let (status, record) = api::decode_reply(&reply[..n]).unwrap();
    let info = api::Info::decode(record).unwrap();
    assert_eq!(status, Status::Ok);
    assert_eq!(info.name(), "sdr-transceiver");
    assert_eq!(info.version, super::VERSION);
    assert_eq!(
        (info.modes, info.max_command, info.spectrum_bins),
        (0x3F, 17, 64)
    );
    assert_eq!(
        (info.min_frequency_hz, info.max_frequency_hz),
        (3_500_000, 21_450_000)
    );

    let n = r.request(1, &[api::API_VERSION], &mut reply).unwrap();
    let (status, record) = api::decode_reply(&reply[..n]).unwrap();
    assert_eq!(
        (status, api::State::decode(record).unwrap()),
        (Status::Ok, r.state())
    );

    let n = r.request(2, &[], &mut reply).unwrap();
    let (status, record) = api::decode_reply(&reply[..n]).unwrap();
    assert_eq!((status, record.len()), (Status::Ok, api::Meters::LEN));

    // Another version, on a read key and on the set key.
    for key in [0, 1, 2, 3] {
        let n = r.request(key, &[9, 1, 0, 0, 0, 0], &mut reply).unwrap();
        assert_eq!(
            api::decode_reply(&reply[..n]).unwrap(),
            (Status::BadVersion, &[][..])
        );
    }
    assert_eq!(r.request(5, &[], &mut reply), Err(HandlerError::NotFound));
    assert_eq!(
        r.request(1, &[], &mut reply[..10]),
        Err(HandlerError::BufferTooSmall)
    );
    assert_eq!(
        r.request(3, &[1, 6, 50], &mut reply[..1]),
        Err(HandlerError::BufferTooSmall)
    );
}

#[test]
fn settings_are_applied_and_read_back() {
    let mut r = radio();
    assert_eq!(set(&mut r, Command::Frequency(14_074_000)), Status::Ok);
    assert_eq!(set(&mut r, Command::Bandwidth(1800)), Status::Ok);
    assert_eq!(set(&mut r, Command::Agc(api::AgcMode::Slow)), Status::Ok);
    assert_eq!(set(&mut r, Command::Volume(40)), Status::Ok);
    assert_eq!(set(&mut r, Command::Power(25)), Status::Ok);
    assert_eq!(set(&mut r, Command::KeyerSpeed(28)), Status::Ok);
    assert_eq!(
        set(&mut r, Command::KeyerMode(api::KeyerMode::Bug)),
        Status::Ok
    );
    assert_eq!(set(&mut r, Command::CwPitch(600)), Status::Ok);
    assert_eq!(set(&mut r, Command::SpectrumRate(10)), Status::Ok);
    assert_eq!(set(&mut r, Command::Rit(-150)), Status::Ok);
    assert_eq!(
        set(
            &mut r,
            Command::AgcTiming {
                attack_ms: 5,
                decay_ms: 300,
                hang_ms: 0
            }
        ),
        Status::Ok
    );
    let s = r.state();
    assert_eq!((s.frequency_hz, s.band), (14_074_000, api::Band::M20 as u8));
    assert_eq!(
        (s.bandwidth_hz, s.agc, s.volume),
        (1800, api::AgcMode::Slow, 40)
    );
    assert_eq!((s.power, s.actual_power), (25, 25));
    assert_eq!(
        (s.keyer_wpm, s.keyer_mode, s.cw_pitch_hz),
        (28, api::KeyerMode::Bug, 600)
    );
    assert_eq!((s.spectrum_fps, s.rit_hz), (10, -150));
    assert_eq!(s.flags & flags::RIT, flags::RIT);
    assert_eq!(s.lo_hz, 14_074_000 - 150, "RIT moves the receive LO");
    assert_eq!(s.seq, 11, "one count per accepted command");
    assert_eq!(set(&mut r, Command::Rit(0)), Status::Ok);
    assert_eq!((r.state().rit_hz, r.state().flags & flags::RIT), (0, 0));
    assert_eq!(r.hardware().lo(), Some(14_074_000));
    // The band changed: the 20 m filter is selected.
    assert!(r.hardware().calls.contains(&Call::Filter(2)));
}

#[test]
fn out_of_range_arguments_change_nothing() {
    let mut r = radio();
    let before = r.state();
    for command in [
        Command::Frequency(1_000_000),
        Command::Frequency(30_000_000),
        Command::Bandwidth(10),
        Command::Bandwidth(20_000),
        Command::Volume(101),
        Command::Power(101),
        Command::KeyerSpeed(4),
        Command::KeyerSpeed(51),
        Command::CwPitch(100),
        Command::CwPitch(2000),
        Command::Rit(-10_000),
        Command::SpectrumRate(21),
        Command::AgcTiming {
            attack_ms: 0,
            decay_ms: 100,
            hang_ms: 0,
        },
        Command::AgcTiming {
            attack_ms: 5,
            decay_ms: 100,
            hang_ms: 20_000,
        },
        Command::Synth {
            bus: 2,
            address: 0x60,
            xtal_hz: 25_000_000,
        },
        Command::Synth {
            bus: 0,
            address: 0x80,
            xtal_hz: 25_000_000,
        },
        Command::Synth {
            bus: 0,
            address: 0x60,
            xtal_hz: 26_000_000,
        },
    ] {
        assert_eq!(set(&mut r, command), Status::OutOfRange, "{command:?}");
    }
    assert_eq!(r.state(), before);
    // Malformed requests answer their status too.
    let mut reply = [0u8; 8];
    for (body, status) in [
        (&[1u8, 1, 0][..], Status::BadLength),
        (&[1, 77], Status::UnknownCommand),
        (&[1, 2, 9], Status::OutOfRange),
    ] {
        let n = r.request(3, body, &mut reply).unwrap();
        assert_eq!(api::decode_reply(&reply[..n]).unwrap().0, status);
    }
}

#[test]
fn the_local_oscillator_follows_mode_pitch_and_band() {
    let mut r = radio();
    assert_eq!(set(&mut r, Command::Mode(api::Mode::Cw)), Status::Ok);
    let s = r.state();
    assert_eq!((s.mode, s.bandwidth_hz), (api::Mode::Cw, 500));
    assert_eq!(
        s.lo_hz,
        7_074_000 - 700,
        "a carrier on the dial is heard at the pitch"
    );
    set(&mut r, Command::CwPitch(500));
    assert_eq!(r.state().lo_hz, 7_074_000 - 500);
    set(&mut r, Command::Mode(api::Mode::CwR));
    assert_eq!(r.state().lo_hz, 7_074_000 + 500);
    set(&mut r, Command::Mode(api::Mode::Am));
    assert_eq!((r.state().lo_hz, r.state().bandwidth_hz), (7_074_000, 6000));

    assert_eq!(set(&mut r, Command::Band(api::Band::M80)), Status::Ok);
    let s = r.state();
    assert_eq!(
        (s.frequency_hz, s.mode, s.band),
        (3_500_000, api::Mode::Lsb, 0)
    );
    set(&mut r, Command::Band(api::Band::M15));
    assert_eq!(
        (r.state().frequency_hz, r.state().mode),
        (21_000_000, api::Mode::Usb)
    );
    assert_eq!(r.hardware().lo(), Some(21_000_000));
}

#[test]
fn a_missing_synthesizer_is_reported_not_fatal() {
    let mut hw = FakeHardware::new();
    hw.synth = false;
    let mut r: TestRadio = Radio::new(
        hw,
        Outputs {
            audio: None,
            tx_iq: None,
            spectrum: None,
        },
        Keys::default(),
    );
    assert_eq!(
        r.state().flags,
        flags::FRONT_END,
        "no synthesizer, nothing bound"
    );
    assert_eq!(set(&mut r, Command::Frequency(10_120_000)), Status::Ok);
    assert_eq!(
        r.state().lo_hz,
        10_120_000,
        "the LO the radio would program"
    );
    let elsewhere = Command::Synth {
        bus: 1,
        address: 0x61,
        xtal_hz: 27_000_000,
    };
    assert_eq!(set(&mut r, elsewhere), Status::Hardware);
    r.hardware().synth = true;
    assert_eq!(set(&mut r, elsewhere), Status::Ok);
    assert_eq!(r.state().flags & flags::SYNTH, flags::SYNTH);
    let seen = r.hardware().synth_config.unwrap();
    assert_eq!(
        (seen.bus, seen.address, seen.xtal_hz),
        (1, 0x61, 27_000_000)
    );
}

#[test]
fn usb_audio_comes_out_of_iq_and_lsb_rejects_it() {
    let mut r = radio();
    set(&mut r, Command::Agc(api::AgcMode::Off));
    feed_tone(&mut r, 48_000, 1000.0, 0.25, 200);
    let (headers, values) = decode(&audio(&mut r).messages);
    assert_eq!(headers.len(), 200);
    for (n, h) in headers.iter().enumerate() {
        assert_eq!(
            (h.channels, h.rate_hz, h.count),
            (1, 48_000, MAX_PAIRS as u16)
        );
        assert_eq!(h.first_index, (n * MAX_PAIRS) as u64);
        assert_eq!(h.timestamp_us, h.first_index * 1_000_000 / 48_000);
    }
    let settled = &values[values.len() / 2..];
    let usb = component(settled, 1000.0, 48_000);
    assert!((usb - 0.25).abs() < 0.02, "{usb}");
    let s = r.state();
    assert_eq!(
        (s.sample_rate_hz, s.flags & flags::IQ_LIVE),
        (48_000, flags::IQ_LIVE)
    );

    // The same signal in LSB: the tone is on the wrong side of the carrier.
    set(&mut r, Command::Mode(api::Mode::Lsb));
    audio(&mut r).messages.clear();
    feed_tone(&mut r, 48_000, 1000.0, 0.25, 200);
    let (_, values) = decode(&audio(&mut r).messages);
    let lsb = component(&values[values.len() / 2..], 1000.0, 48_000);
    assert!(20.0 * (lsb / usb).log10() < -40.0, "{lsb}");

    let m = r.meters();
    assert_eq!(
        (m.iq_batches, m.audio_batches, m.iq_lost, m.dropped),
        (400, 400, 0, 0)
    );
}

#[test]
fn the_stream_rate_is_the_bindings_choice() {
    let mut r = radio();
    set(&mut r, Command::Agc(api::AgcMode::Off));
    set(&mut r, Command::Bandwidth(2400));
    set(&mut r, Command::Volume(50));
    feed_tone(&mut r, 8000, 1000.0, 0.5, 100);
    assert_eq!(r.state().sample_rate_hz, 8000);
    assert_eq!(
        (r.state().bandwidth_hz, r.state().volume),
        (2400, 50),
        "settings survive"
    );
    let (headers, values) = decode(&audio(&mut r).messages);
    assert!(headers.iter().all(|h| h.rate_hz == 8000));
    let level = component(&values[values.len() / 2..], 1000.0, 8000);
    assert!((level - 0.25).abs() < 0.02, "{level}");
}

#[test]
fn lost_and_malformed_batches_are_counted() {
    let mut r = radio();
    let pairs = [100i16; 2 * MAX_PAIRS];
    r.on_iq(&batch(0, 48_000, 2, &pairs));
    r.on_iq(&batch(360, 48_000, 2, &pairs)); // 240 samples missing
    r.on_iq(b"not a batch");
    r.on_iq(&batch(480, 48_000, 1, &pairs[..8])); // mono on the I/Q channel
    r.on_tx_audio(&batch(0, 16_000, 2, &pairs[..8])); // stereo on the audio channel
    r.on_tx_audio(b"junk");
    let m = r.meters();
    assert_eq!((m.iq_batches, m.iq_lost, m.dropped), (2, 240, 4));
    // The audio index has no gap: lost input is not invented.
    let (headers, _) = decode(&audio(&mut r).messages);
    assert_eq!(headers[1].first_index, MAX_PAIRS as u64);

    // A node that refuses the publication: counted, not fatal.
    audio(&mut r).refuse = true;
    r.on_iq(&batch(480, 48_000, 2, &pairs));
    assert_eq!(r.meters().dropped, 5);
    // Without the audio channel the receiver still runs (meters, spectrum).
    r.outputs().audio = None;
    r.on_iq(&batch(600, 48_000, 2, &pairs));
    let m = r.meters();
    assert_eq!((m.iq_batches, m.audio_batches, m.dropped), (4, 2, 5));
    assert_eq!(r.state().flags & flags::AUDIO_BOUND, 0);
}

#[test]
fn meters_report_level_s_units_and_clipping() {
    let mut r = radio();
    feed_tone(&mut r, 48_000, 1000.0, 0.1, 100);
    let mut m = r.meters();
    for _ in 0..40 {
        m = r.meters();
    }
    assert!(
        (f64::from(m.signal_dbfs_x10) / 10.0 + 20.0).abs() < 1.0,
        "{m:?}"
    );
    assert_eq!(
        (m.s_units, m.db_over_s9),
        (9, 5),
        "-20 dBFS is 6 dB over S9 (-26 dBFS)"
    );
    assert!(
        m.agc_gain_db_x10 > 100,
        "the AGC lifts a -20 dBFS signal: {m:?}"
    );
    assert_eq!(m.flags, 0);
    assert_eq!((m.swr_x100, m.forward_raw), (0, 0));

    r.on_iq(&batch(
        100 * MAX_PAIRS as u64,
        48_000,
        2,
        &[i16::MAX; 2 * MAX_PAIRS],
    ));
    assert_eq!(
        r.meters().flags & meter_flags::IQ_CLIP,
        meter_flags::IQ_CLIP
    );
    assert_eq!(r.meters().flags & meter_flags::IQ_CLIP, 0, "reported once");
}

#[test]
fn spectrum_frames_come_at_the_requested_rate_with_the_tone_on_its_bin() {
    let mut r = radio();
    assert_eq!(set(&mut r, Command::SpectrumRate(10)), Status::Ok);
    feed_tone(&mut r, 48_000, 6000.0, 0.1, 400); // one second
    let frames = r.outputs().spectrum.as_ref().unwrap().messages.clone();
    assert_eq!(frames.len(), 10);
    for (n, frame) in frames.iter().enumerate() {
        let (header, bins) = api::SpectrumHeader::decode(frame).unwrap();
        assert_eq!((header.seq, header.bins, header.flags), (n as u32, 64, 0));
        assert_eq!((header.center_hz, header.span_hz), (7_074_000, 48_000));
        let peak = bins.iter().enumerate().max_by_key(|(_, v)| **v).unwrap();
        // +6 kHz is 8 bins of 750 Hz above the centre; -20 dBFS.
        assert_eq!(peak.0, 32 + 8);
        assert!((-127.5 + f64::from(*peak.1) / 2.0 + 20.0).abs() <= 0.5);
    }
    set(&mut r, Command::SpectrumRate(0));
    feed_tone(&mut r, 48_000, 6000.0, 0.1, 100);
    assert_eq!(r.outputs().spectrum.as_ref().unwrap().messages.len(), 10);
}

#[test]
fn ptt_runs_the_tr_sequence_and_back() {
    let mut r = radio();
    r.poll(0);
    r.hardware().clear();
    assert_eq!(set(&mut r, Command::Ptt(true)), Status::Ok);
    r.poll(1);
    assert_eq!(r.state().tx_state, api::TxState::SwitchingToTx);
    assert_eq!(
        r.hardware().calls,
        [Call::Transmit(true)],
        "relay first, PA still off"
    );
    run_ms(&mut r, 2, 8);
    assert_eq!(
        r.state().tx_state,
        api::TxState::SwitchingToTx,
        "10 ms relay time"
    );
    run_ms(&mut r, 11, 2);
    let s = r.state();
    assert_eq!(
        (s.tx_state, s.flags & flags::PTT),
        (api::TxState::Tx, flags::PTT)
    );
    assert_eq!(
        r.hardware().calls,
        [Call::Transmit(true), Call::Pa(Some(50))]
    );

    // A new power level applies from the next transmission.
    set(&mut r, Command::Power(25));
    r.poll(14);
    assert_eq!((r.state().power, r.state().actual_power), (25, 50));
    assert_eq!(r.hardware().calls.last(), Some(&Call::Pa(Some(50))));

    r.hardware().clear();
    assert_eq!(set(&mut r, Command::Ptt(false)), Status::Ok);
    run_ms(&mut r, 15, 3);
    assert_eq!(r.state().tx_state, api::TxState::Rx);
    assert_eq!(
        r.hardware().calls,
        [Call::Pa(None), Call::Transmit(false)],
        "PA off first"
    );
    set(&mut r, Command::Ptt(true));
    run_ms(&mut r, 19, 30);
    assert_eq!(r.hardware().calls.last(), Some(&Call::Pa(Some(25))));
}

#[test]
fn transmit_is_refused_outside_the_amateur_bands() {
    let mut r = radio();
    assert_eq!(set(&mut r, Command::Frequency(5_000_000)), Status::Ok);
    assert_eq!(r.state().band, api::BAND_NONE);
    assert_eq!(set(&mut r, Command::Ptt(true)), Status::Refused);
    set(&mut r, Command::Mode(api::Mode::Cw));
    assert_eq!(set(&mut r, Command::Key(true)), Status::Refused);
    assert_eq!(set(&mut r, Command::CwText(b"CQ")), Status::Refused);
    run_ms(&mut r, 0, 30);
    assert_eq!(r.state().tx_state, api::TxState::Rx);
    // And a transmitting radio does not follow the dial out of the band.
    set(&mut r, Command::Frequency(7_100_000));
    set(&mut r, Command::Mode(api::Mode::Usb));
    key_up(&mut r);
    assert_eq!(set(&mut r, Command::Frequency(5_000_000)), Status::Refused);
    assert_eq!(r.state().frequency_hz, 7_100_000);
}

#[test]
fn transmit_audio_becomes_single_sideband_iq_while_transmitting() {
    let mut r = radio();
    let tone: Vec<i16> = (0..160 * 50)
        .map(|k| {
            let p = 2.0 * std::f64::consts::PI * 1000.0 * f64::from(k) / 16_000.0;
            (0.5 * p.sin() * 32767.0) as i16
        })
        .collect();
    // Receiving: transmit audio is discarded.
    r.on_tx_audio(&batch(0, 16_000, 1, &tone[..160]));
    assert!(r.outputs().tx_iq.as_ref().unwrap().messages.is_empty());

    let t = key_up(&mut r);
    for (n, chunk) in tone.chunks(160).enumerate() {
        r.on_tx_audio(&batch(n as u64 * 160, 16_000, 1, chunk));
    }
    r.poll(t + 1);
    assert_eq!(r.state().flags & flags::TX_AUDIO_LIVE, flags::TX_AUDIO_LIVE);
    let messages = r.outputs().tx_iq.as_ref().unwrap().messages.clone();
    assert_eq!(messages.len(), 100, "160 samples are 120 + 40 pairs");
    let (headers, pairs) = decode(&messages);
    assert_eq!((headers[0].count, headers[1].count), (120, 40));
    assert_eq!((headers[0].channels, headers[0].rate_hz), (2, 16_000));
    assert_eq!((headers[1].first_index, headers[2].first_index), (120, 160));
    assert_eq!(headers[1].timestamp_us, 7500);
    let settled = &pairs[pairs.len() / 2..];
    let upper = complex_component(settled, 1000.0, 16_000);
    let lower = complex_component(settled, -1000.0, 16_000);
    assert!((upper - 0.5).abs() < 0.03, "{upper}");
    assert!(20.0 * (lower / upper).log10() < -40.0, "{lower}");

    // While transmitting the receive audio is silence.
    audio(&mut r).messages.clear();
    feed_tone(&mut r, 48_000, 1000.0, 0.5, 4);
    let (_, values) = decode(&audio(&mut r).messages);
    assert!(values.len() == 480 && values.iter().all(|v| *v == 0));
}

#[test]
fn high_swr_cuts_power_and_very_high_swr_stops_the_transmitter() {
    let mut r = radio();
    let t = key_up(&mut r);
    // rho^2 = 0.3: SWR 3.4, above the 3:1 limit.
    r.hardware().swr = Some(SwrReading {
        forward: 1000,
        reflected: 300,
    });
    let t = run_ms(&mut r, t + 1, 25);
    let s = r.state();
    assert_eq!(s.tx_state, api::TxState::Tx);
    assert!(
        s.actual_power < 50 && s.actual_power >= 10,
        "{}",
        s.actual_power
    );
    assert_eq!(s.flags & flags::SWR_TRIP, flags::SWR_TRIP);
    assert_eq!(
        r.hardware().calls.last(),
        Some(&Call::Pa(Some(s.actual_power)))
    );
    let m = r.meters();
    assert_eq!(m.flags & meter_flags::SWR_VALID, meter_flags::SWR_VALID);
    assert!((330..350).contains(&m.swr_x100), "{}", m.swr_x100);
    assert_eq!((m.forward_raw, m.reflected_raw), (1000, 300));

    // rho^2 = 0.6: SWR 7.9, above 5:1.
    r.hardware().swr = Some(SwrReading {
        forward: 1000,
        reflected: 600,
    });
    r.hardware().clear();
    let t = run_ms(&mut r, t + 1, 15);
    assert_eq!(r.state().tx_state, api::TxState::Inhibited);
    assert_eq!(
        &r.hardware().calls[..2],
        &[Call::Pa(None), Call::Transmit(false)]
    );
    assert_eq!(
        r.meters().flags & meter_flags::SWR_VALID,
        0,
        "not transmitting"
    );
    // PTT is still held: it has to be released before the next attempt.
    set(&mut r, Command::Ptt(false));
    let t = run_ms(&mut r, t + 1, 5);
    assert_eq!(r.state().tx_state, api::TxState::Rx);
    r.hardware().swr = None;
    assert_eq!(set(&mut r, Command::Ptt(true)), Status::Ok);
    run_ms(&mut r, t + 1, 30);
    assert_eq!(r.state().tx_state, api::TxState::Tx);
    assert_eq!(
        r.state().flags & flags::SWR_TRIP,
        0,
        "a fresh PTT clears the indication"
    );
}

#[test]
fn ptt_is_refused_while_tripped_and_held() {
    let mut r = radio();
    let t = key_up(&mut r);
    r.hardware().swr = Some(SwrReading {
        forward: 1000,
        reflected: 900,
    });
    run_ms(&mut r, t + 1, 15);
    assert_eq!(r.state().tx_state, api::TxState::Inhibited);
    // A client that lost track and asks again without releasing.
    r.ptt = false;
    assert_eq!(set(&mut r, Command::Ptt(true)), Status::Refused);
}

#[test]
fn cw_text_keys_the_transmitter_with_semi_break_in() {
    let mut r = radio();
    set(&mut r, Command::Mode(api::Mode::Usb));
    assert_eq!(
        set(&mut r, Command::CwText(b"E")),
        Status::Refused,
        "not in CW"
    );
    assert_eq!(set(&mut r, Command::Key(true)), Status::Refused);
    set(&mut r, Command::Mode(api::Mode::Cw));
    set(&mut r, Command::KeyerSpeed(20));
    r.poll(0);
    r.hardware().clear();

    assert_eq!(set(&mut r, Command::CwText(b"EE")), Status::Ok);
    assert_eq!(
        set(&mut r, Command::CwText(b"T")),
        Status::Refused,
        "still sending"
    );
    assert!(
        r.hardware().clock,
        "the 1 kHz keyer clock runs while sending"
    );
    assert_eq!(r.state().cw_pending, 2);
    let mut key_times = Vec::new();
    let mut tx_lo = None;
    for t in 1..=900 {
        let before = r.hardware().calls.len();
        r.poll(t);
        for call in &r.hardware().calls[before..] {
            match call {
                Call::Key(down) => key_times.push((t, *down)),
                Call::Lo(hz) if tx_lo.is_none() => tx_lo = Some(*hz),
                _ => {}
            }
        }
    }
    // Two dits of 60 ms, 180 ms apart (dit + character gap), the first
    // delayed by the relay time.
    let downs: Vec<u32> = key_times.iter().filter(|k| k.1).map(|k| k.0).collect();
    let ups: Vec<u32> = key_times.iter().filter(|k| !k.1).map(|k| k.0).collect();
    assert_eq!((downs.len(), ups.len()), (2, 2), "{key_times:?}");
    assert!(
        (ups[0] - downs[0]) <= 60 && (ups[0] - downs[0]) >= 45,
        "{key_times:?}"
    );
    assert_eq!(ups[1] - downs[1], 60);
    assert_eq!(downs[1] - ups[0], 180);
    assert_eq!(
        tx_lo,
        Some(7_074_000),
        "transmit on the dial frequency, not offset by the pitch"
    );

    // 300 ms after the last element the radio is receiving again.
    let s = r.state();
    assert_eq!(
        (s.tx_state, s.cw_pending, s.flags & flags::KEY_DOWN),
        (api::TxState::Rx, 0, 0)
    );
    assert_eq!(s.lo_hz, 7_074_000 - 700);
    assert!(
        !r.hardware().clock,
        "the clock stops when the keyer is idle"
    );
    let calls = &r.hardware().calls;
    let position = |c: Call| calls.iter().position(|x| *x == c).unwrap();
    assert!(position(Call::Transmit(true)) < position(Call::Pa(Some(50))));
    assert!(position(Call::Pa(Some(50))) < position(Call::Key(true)));
    assert!(position(Call::Pa(None)) < position(Call::Transmit(false)));
}

#[test]
fn the_straight_key_and_leaving_cw() {
    let mut r = radio();
    set(&mut r, Command::Mode(api::Mode::Cw));
    assert_eq!(set(&mut r, Command::Key(true)), Status::Ok);
    let t = run_ms(&mut r, 0, 30);
    let s = r.state();
    assert_eq!(
        (s.tx_state, s.flags & flags::KEY_DOWN),
        (api::TxState::Tx, flags::KEY_DOWN)
    );
    assert_eq!(r.hardware().calls.last(), Some(&Call::Key(true)));
    // Changing mode with the key down releases it and stops transmitting.
    set(&mut r, Command::CwText(b"TEST"));
    set(&mut r, Command::Mode(api::Mode::Usb));
    run_ms(&mut r, t + 1, 400);
    let s = r.state();
    assert_eq!(
        (s.tx_state, s.flags & flags::KEY_DOWN, s.cw_pending),
        (api::TxState::Rx, 0, 0)
    );
    assert!(r.hardware().calls.contains(&Call::Key(false)));
}

#[test]
fn paddles_key_through_the_iambic_keyer() {
    let mut r = radio();
    set(&mut r, Command::Mode(api::Mode::Cw));
    r.poll(0);
    r.paddle_edge();
    assert!(
        r.hardware().clock,
        "an edge starts the clock so the paddles are read"
    );
    r.hardware().paddles = Some(PaddleState::new(true, false));
    run_ms(&mut r, 1, 400);
    r.hardware().paddles = Some(PaddleState::new(false, false));
    run_ms(&mut r, 402, 600);
    let keys: Vec<bool> = r
        .hardware()
        .calls
        .iter()
        .filter_map(|c| match c {
            Call::Key(down) => Some(*down),
            _ => None,
        })
        .collect();
    // A held dit paddle sends a string of dits.
    assert!(keys.len() >= 4 && keys.len().is_multiple_of(2), "{keys:?}");
    assert!(keys.chunks(2).all(|p| p == [true, false]));
    assert_eq!(r.state().tx_state, api::TxState::Rx);
    assert!(!r.hardware().clock);

    // Outside CW an edge does nothing.
    set(&mut r, Command::Mode(api::Mode::Usb));
    r.paddle_edge();
    assert!(!r.hardware().clock);
}

#[test]
fn cat_text_controls_the_same_radio() {
    let mut r = radio();
    let mut reply = [0u8; 128];
    let mut cat = |r: &mut TestRadio, text: &str| {
        let n = r.request(4, text.as_bytes(), &mut reply).unwrap();
        String::from_utf8(reply[..n].to_vec()).unwrap()
    };
    assert_eq!(
        cat(&mut r, "FA;MD;ID;PC;"),
        "FA00007074000;MD2;ID019;PC050;"
    );
    assert_eq!(cat(&mut r, "FA00014074000;MD3;PC030;"), "");
    let s = r.state();
    assert_eq!(
        (s.frequency_hz, s.mode, s.power),
        (14_074_000, api::Mode::Cw, 30)
    );
    assert!(cat(&mut r, "IF;").starts_with("IF00014074000"));
    assert_eq!(cat(&mut r, "TX;"), "");
    run_ms(&mut r, 0, 30);
    assert_eq!(r.state().tx_state, api::TxState::Tx);
    assert_eq!(cat(&mut r, "RX;"), "");
    run_ms(&mut r, 31, 30);
    assert_eq!(
        cat(&mut r, "ZZ;;NB1;"),
        "?;?;?;",
        "what is not understood answers ?;"
    );
    // A command split over two requests is still one command.
    assert_eq!(cat(&mut r, "FA0000"), "");
    assert_eq!(cat(&mut r, "7030000;FA;"), "FA00007030000;");
    // Outside the radio's range, and transmit outside a band.
    assert_eq!(cat(&mut r, "FA00005000000;TX;"), "?;");
    assert_eq!(r.state().frequency_hz, 5_000_000);
    // A reply buffer too small for the response drops it, not the radio.
    assert_eq!(r.request(4, b"FA;", &mut reply[..4]), Ok(0));
}

#[test]
fn state_is_published_on_change_and_every_second_meters_five_times_a_second() {
    let mut r = radio();
    run_ms(&mut r, 0, 2000);
    let count =
        |r: &mut TestRadio, key: &str| r.publisher().0.iter().filter(|p| p.0 == key).count();
    assert_eq!(
        count(&mut r, api::keys::STATUS),
        3,
        "at the start and after each second"
    );
    assert_eq!(count(&mut r, api::keys::METER), 10);
    set(&mut r, Command::Volume(10));
    r.poll(2001);
    assert_eq!(
        count(&mut r, api::keys::STATUS),
        4,
        "a change is published at once"
    );
    let (key, message) = r.publisher().0.last().unwrap().clone();
    assert_eq!(key, api::keys::STATUS);
    let state = api::State::decode(api::decode_publication(&message).unwrap()).unwrap();
    assert_eq!(state.volume, 10);
    let meter = r
        .publisher()
        .0
        .iter()
        .find(|p| p.0 == api::keys::METER)
        .unwrap()
        .1
        .clone();
    assert!(api::Meters::decode(api::decode_publication(&meter).unwrap()).is_ok());
    // A clock that jumps (a stalled node) advances at most 100 ms a call.
    r.poll(60_000);
    assert_eq!(count(&mut r, api::keys::STATUS), 4);
}

#[test]
fn a_stream_goes_stale_a_second_after_its_last_batch() {
    let mut r = radio();
    r.poll(0);
    feed_tone(&mut r, 48_000, 1000.0, 0.1, 1);
    assert_eq!(r.state().flags & flags::IQ_LIVE, flags::IQ_LIVE);
    run_ms(&mut r, 1, 1100);
    assert_eq!(r.state().flags & flags::IQ_LIVE, 0);
}

#[test]
fn a_bridge_without_forward_power_is_not_an_swr_reading() {
    // No drive yet, or a node whose ADC pins read 0: forward 0 would
    // compute as an infinite SWR and trip the transmitter at key-up.
    let mut r = radio();
    r.hardware().swr = Some(SwrReading {
        forward: 0,
        reflected: 0,
    });
    let t = key_up(&mut r);
    run_ms(&mut r, t + 1, 50);
    assert_eq!(r.state().tx_state, api::TxState::Tx);
    assert_eq!(r.meters().flags & meter_flags::SWR_VALID, 0);
    r.hardware().swr = Some(SwrReading {
        forward: 2000,
        reflected: 80,
    });
    run_ms(&mut r, t + 52, 20);
    let m = r.meters();
    assert_eq!(m.flags & meter_flags::SWR_VALID, meter_flags::SWR_VALID);
    assert!((140..160).contains(&m.swr_x100), "{}", m.swr_x100);
}
