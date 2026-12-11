//! The `sdr-tools` binary end to end: a binding file, and analysis and
//! decoding of simulator output.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use middleware::stream::samples::{BatchHeader, SampleFormat, SensorKind, encode_i16};
use sdr_api as api;

fn tool(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sdr-tools"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Simulator lines publishing one second of a 1 kHz tone on `key`.
fn tone_log(key: &str, skip: Option<u64>) -> String {
    let mut log = String::from("loaded x.wasm\n[     0 ms] log started\n");
    for b in 0..100u64 {
        if Some(b) == skip {
            continue;
        }
        let values: Vec<i16> = (0..80)
            .map(|k| {
                let n = (b * 80 + k) as f64;
                (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * n / 8000.0).sin() * 32767.0) as i16
            })
            .collect();
        let header = BatchHeader {
            kind: SensorKind::Microphone,
            format: SampleFormat::I16,
            channels: 1,
            rate_hz: 8000,
            first_index: b * 80,
            timestamp_us: 0,
            count: 80,
            range: 0,
            scale: 0,
        };
        let mut out = [0u8; 512];
        let n = encode_i16(&header, &values, &mut out).unwrap();
        log += &format!(
            "[{:>6} ms] radio: publish {key} 0x{}\n",
            b * 10,
            hex(&out[..n])
        );
    }
    log
}

#[test]
fn analyze_measures_a_stream_and_enforces_limits() {
    let log = tone_log("radio/audio", None);
    let out = tool(
        &[
            "analyze",
            "--key",
            "radio/audio",
            "--expect-hz",
            "1000",
            "--min-snr-db",
            "40",
            "--max-lost",
            "0",
            "--min-batches",
            "100",
        ],
        &log,
    );
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("100 batches, 8000 samples at 8000 Hz, 1 channel(s), 0 lost"));
    assert!(
        stdout.contains("strongest tone +1000 Hz at -6.0 dBFS"),
        "{stdout}"
    );

    // The wrong frequency, a window, and a gap each fail with exit 1.
    let out = tool(
        &["analyze", "--key", "radio/audio", "--expect-hz", "700"],
        &log,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).contains("FAIL: tone frequency"));
    let out = tool(
        &[
            "analyze",
            "--key",
            "radio/audio",
            "--from-ms",
            "500",
            "--to-ms",
            "600",
            "--min-batches",
            "50",
        ],
        &log,
    );
    assert!(text(&out.stdout).contains("10 batches") && out.status.code() == Some(1));
    let gap = tone_log("radio/audio", Some(40));
    let out = tool(
        &["analyze", "--key", "radio/audio", "--max-lost", "0"],
        &gap,
    );
    let stdout = text(&out.stdout);
    assert!(stdout.contains("80 lost") && stdout.contains("FAIL: too many lost samples"));

    // Another key: nothing to measure, which fails only when expected.
    let out = tool(&["analyze", "--key", "radio/none"], &log);
    assert!(out.status.success() && text(&out.stdout).contains("too few samples"));
    let out = tool(
        &["analyze", "--key", "radio/none", "--expect-hz", "1000"],
        &log,
    );
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn decode_prints_the_control_api_as_text() {
    let state = api::State {
        mode: api::Mode::Cw,
        band: 1,
        tx_state: api::TxState::Rx,
        agc: api::AgcMode::Fast,
        frequency_hz: 7_030_000,
        lo_hz: 7_029_300,
        bandwidth_hz: 500,
        cw_pitch_hz: 700,
        volume: 80,
        power: 50,
        actual_power: 50,
        keyer_mode: api::KeyerMode::IambicA,
        keyer_wpm: 22,
        spectrum_fps: 0,
        flags: 4,
        rit_hz: 0,
        cw_pending: 0,
        sample_rate_hz: 48_000,
        seq: 3,
    };
    let mut record = [0u8; 64];
    let n = state.encode(&mut record).unwrap();
    let mut reply = [0u8; 64];
    let r = api::encode_reply(api::Status::Ok, &record[..n], &mut reply).unwrap();
    let mut publication = [0u8; 64];
    let p = api::encode_publication(&record[..n], &mut publication).unwrap();

    let meters = api::Meters {
        s_units: 7,
        swr_x100: 150,
        signal_dbfs_x10: -385,
        ..api::Meters::default()
    };
    let m = meters.encode(&mut record).unwrap();
    let mut meter_reply = [0u8; 64];
    let mr = api::encode_reply(api::Status::Ok, &record[..m], &mut meter_reply).unwrap();

    let mut name = [0u8; 16];
    name[..3].copy_from_slice(b"sdr");
    let info = api::Info {
        version: [0, 2, 0],
        spectrum_bins: 64,
        modes: 0x3F,
        max_cw_text: 48,
        max_command: 17,
        min_frequency_hz: 3_500_000,
        max_frequency_hz: 21_450_000,
        name,
    };
    let i = info.encode(&mut record).unwrap();
    let mut info_reply = [0u8; 64];
    let ir = api::encode_reply(api::Status::Ok, &record[..i], &mut info_reply).unwrap();

    let mut spectrum = [0u8; 80];
    api::SpectrumHeader {
        flags: 1,
        bins: 64,
        center_hz: 7_074_000,
        span_hz: 48_000,
        seq: 5,
    }
    .encode(&mut spectrum)
    .unwrap();
    spectrum[16 + 40] = 215;

    let log = format!(
        "[     0 ms] reply app/sdr/set {}\n\
         [    10 ms] publish app/sdr/status 0x{}\n\
         [    20 ms] reply app/sdr/meters {}\n\
         [    30 ms] reply app/sdr/info {}\n\
         [    40 ms] reply app/sdr/set 0104\n\
         [    50 ms] reply app/sdr/cat {}\n\
         [    60 ms] publish radio/spectrum 0x{}\n\
         [    70 ms] publish other/key 0x00\n\
         [    80 ms] reply app/sdr/state ff\n",
        hex(&reply[..r]),
        hex(&publication[..p]),
        hex(&meter_reply[..mr]),
        hex(&info_reply[..ir]),
        hex(b"FA00007030000;"),
        hex(&spectrum),
    );
    let out = tool(&["decode", "--spectrum-key", "radio/spectrum"], &log);
    let stdout = text(&out.stdout);
    assert!(out.status.success());
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 7, "{stdout}");
    assert!(lines[0].contains("reply app/sdr/set mode Cw freq 7030000 Hz lo 7029300 Hz bw 500 Hz"));
    assert!(lines[0].contains("keyer IambicA 22 wpm") && lines[0].contains("seq 3"));
    assert!(lines[1].contains("publish app/sdr/status mode Cw"));
    assert!(lines[2].contains("S7+0 signal -38.5 dBFS") && lines[2].contains("swr 1.50"));
    assert!(lines[3].contains("sdr 0.2.0 modes 0x3f 3500000-21450000 Hz"));
    assert!(lines[4].ends_with("OutOfRange"));
    assert!(lines[5].contains("cat \"FA00007030000;\""));
    assert!(
        lines[6].contains("peak bin 40 (+6000 Hz) -20.0 dBFS (tx)"),
        "{}",
        lines[6]
    );
}

#[test]
fn bind_writes_a_record_and_bad_arguments_are_reported() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let image = dir.join("image.wasm");
    let record = dir.join("image.bind");
    std::fs::write(&image, b"\0asm fake image").unwrap();
    let out = tool(
        &[
            "bind",
            image.to_str().unwrap(),
            record.to_str().unwrap(),
            "iq=radio/iq",
            "audio=key:radio/audio",
        ],
        "",
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("2 channels"));
    let bytes = std::fs::read(&record).unwrap();
    let binding = middleware::loader::binding::Binding::decode(&bytes).unwrap();
    assert!(binding.target("iq").is_some() && binding.target("audio").is_some());

    for args in [
        &["bind"][..],
        &["bind", "/nonexistent/x.wasm", "/tmp/x.bind"],
        &[
            "bind",
            image.to_str().unwrap(),
            "/nonexistent/dir/x.bind",
            "iq=radio/iq",
        ],
        &[
            "bind",
            image.to_str().unwrap(),
            record.to_str().unwrap(),
            "no-equals",
        ],
        &["analyze"],
        &["analyze", "--key", "k", "--from-ms", "soon"],
        &["frobnicate"],
        &[],
    ] {
        let out = tool(args, "");
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(!out.stderr.is_empty());
    }
}
