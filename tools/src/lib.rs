//! Host tools for the SDR payload.
//!
//! * [`binding`] writes the binding record `payload-sim --bind` takes
//!   (`mwctl bind` builds the same record but installs it on a device).
//! * [`simlog`] reads what `payload-sim` prints: publications and replies.
//! * [`analysis`] measures a stream of sample batches: continuity, the
//!   strongest tone, its level and the signal-to-noise ratio.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Binding records.
pub mod binding {
    use middleware::Key;
    use middleware::loader::binding::{BINDING_MAX, Binding, Target};
    use middleware::loader::trust::Version;
    use sha2::{Digest, Sha256};

    /// Encodes a binding of `specs` (`CHANNEL=KEY`) for `image`.
    pub fn record(image: &[u8], version: u32, specs: &[String]) -> Result<Vec<u8>, String> {
        let pairs: Vec<(&str, &str)> = specs
            .iter()
            .map(|s| {
                s.split_once('=')
                    .ok_or_else(|| format!("{s:?}: expected CHANNEL=KEY"))
            })
            .collect::<Result<_, _>>()?;
        let sha: [u8; 32] = Sha256::digest(image).into();
        let mut binding = Binding::new(sha, Version(version));
        for (name, key) in &pairs {
            let key = key.strip_prefix("key:").unwrap_or(key);
            let key = Key::new(key).map_err(|e| format!("key {key:?}: {e:?}"))?;
            binding
                .bind(name, Target::Key(key))
                .map_err(|e| format!("{name}: {e:?}"))?;
        }
        let mut out = [0u8; BINDING_MAX];
        let len = binding.encode(&mut out).ok_or("binding too large")?;
        Ok(out[..len].to_vec())
    }
}

/// Lines of `payload-sim` output.
pub mod simlog {
    /// One publication or reply.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Message {
        /// The simulator's clock in ms.
        pub time_ms: u64,
        /// `true` for `reply`, `false` for `publish`.
        pub reply: bool,
        /// The key.
        pub key: String,
        /// The bytes (text publications as their UTF-8 bytes).
        pub data: Vec<u8>,
    }

    fn hex(text: &str) -> Option<Vec<u8>> {
        // `from_str_radix` alone would also take a sign (`+f`).
        if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        (0..text.len() / 2)
            .map(|i| u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok())
            .collect()
    }

    /// Parses one line: `[  120 ms] publish <key> 0x<hex>` or
    /// `[  120 ms] reply <key> <hex>`, with an optional board label
    /// before the verb. Other lines are `None`.
    pub fn parse(line: &str) -> Option<Message> {
        let rest = line.strip_prefix('[')?;
        let (time, rest) = rest.split_once(" ms] ")?;
        let time_ms = time.trim().parse().ok()?;
        let mut words = rest.split(' ').peekable();
        let mut verb = words.next()?;
        if verb != "publish" && verb != "reply" {
            // A `--peer` run labels each line with the board's name.
            verb = words.next()?;
        }
        let reply = match verb {
            "publish" => false,
            "reply" => true,
            _ => return None,
        };
        let key = words.next()?.to_string();
        let body = words.collect::<Vec<_>>().join(" ");
        let data = if reply {
            if body == "-" { Vec::new() } else { hex(&body)? }
        } else {
            match body.strip_prefix("0x").and_then(hex) {
                Some(bytes) => bytes,
                None => body.into_bytes(),
            }
        };
        Some(Message {
            time_ms,
            reply,
            key,
            data,
        })
    }
}

/// Measurements on sample batches.
pub mod analysis {
    use middleware::stream::samples;

    /// A stream of batches put back together.
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct Stream {
        /// Batches decoded.
        pub batches: usize,
        /// Messages that were not valid batches.
        pub malformed: usize,
        /// Sample rate in Hz of the last batch.
        pub rate_hz: u32,
        /// Channels per sample.
        pub channels: u8,
        /// Samples missing between batches (gaps in `first_index`).
        pub lost: u64,
        /// The samples: real, or I and Q, scaled to ±1.0.
        pub samples: Vec<(f64, f64)>,
        /// The index the next batch should start at.
        next_index: u64,
    }

    impl Stream {
        /// Adds one message of the stream.
        pub fn push(&mut self, message: &[u8]) {
            let Ok(batch) = samples::decode(message) else {
                self.malformed += 1;
                return;
            };
            let h = batch.header;
            if self.batches > 0 {
                let expected = self.next_index;
                self.lost += h.first_index.saturating_sub(expected);
            }
            self.next_index = h.next_index();
            self.batches += 1;
            self.rate_hz = h.rate_hz;
            self.channels = h.channels;
            let values: Vec<f64> = batch.i16_values().map(|v| f64::from(v) / 32768.0).collect();
            match h.channels {
                2 => self
                    .samples
                    .extend(values.as_chunks::<2>().0.iter().map(|p| (p[0], p[1]))),
                _ => self.samples.extend(values.iter().map(|v| (*v, 0.0))),
            }
        }
    }

    /// The strongest tone of a signal.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct Tone {
        /// Frequency in Hz (negative: below the carrier, I/Q only).
        pub freq_hz: f64,
        /// Level in dB relative to full scale (a full-scale sine is 0).
        pub level_dbfs: f64,
        /// Tone power over everything else, in dB.
        pub snr_db: f64,
    }

    /// Amplitude of the component of `x` at `freq_hz`.
    fn component(x: &[(f64, f64)], freq_hz: f64, rate_hz: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (k, (i, q)) in x.iter().enumerate() {
            let p = -2.0 * std::f64::consts::PI * freq_hz * k as f64 / rate_hz;
            let (s, c) = p.sin_cos();
            re += i * c - q * s;
            im += i * s + q * c;
        }
        (re * re + im * im).sqrt() / x.len() as f64
    }

    /// Finds the strongest tone of `x` (sampled at `rate_hz`; `complex`
    /// for I/Q) on a 1 Hz grid, at least `min_hz` from 0 Hz.
    pub fn strongest_tone(
        x: &[(f64, f64)],
        rate_hz: u32,
        complex: bool,
        min_hz: f64,
    ) -> Option<Tone> {
        if x.len() < 64 || rate_hz == 0 {
            return None;
        }
        let rate = f64::from(rate_hz);
        let limit = (rate / 2.0) as i64 - 1;
        let start = if complex { -limit } else { 0 };
        let search = |from: i64, to: i64, step: usize| {
            (from..=to)
                .step_by(step)
                .filter(|f| (*f as f64).abs() >= min_hz)
                .map(|f| (f, component(x, f as f64, rate)))
                .max_by(|a, b| a.1.total_cmp(&b.1))
        };
        // Coarse on the analysis window's resolution, then every hertz.
        let resolution = ((rate / x.len() as f64) / 2.0).clamp(1.0, 50.0) as usize;
        let (coarse, _) = search(start, limit, resolution)?;
        let (freq, amplitude) = search(coarse - resolution as i64, coarse + resolution as i64, 1)?;
        // A real tone's energy is split between +f and -f.
        let amplitude = if complex { amplitude } else { 2.0 * amplitude };
        let tone_power = if complex {
            amplitude * amplitude
        } else {
            amplitude * amplitude / 2.0
        };
        let total: f64 = x.iter().map(|(i, q)| i * i + q * q).sum::<f64>() / x.len() as f64;
        let rest = (total - tone_power).max(total * 1e-12).max(1e-30);
        Some(Tone {
            freq_hz: freq as f64,
            level_dbfs: 20.0 * amplitude.max(1e-15).log10(),
            snr_db: 10.0 * (tone_power.max(1e-30) / rest).log10(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use middleware::loader::binding::{Binding, Target};
    use middleware::stream::samples::{BatchHeader, SampleFormat, SensorKind, encode_i16};

    #[test]
    fn a_binding_names_the_image_and_its_keys() {
        let specs = [
            "iq=key:radio/iq".to_string(),
            "audio=radio/audio".to_string(),
        ];
        let record = binding::record(b"image", 7, &specs).unwrap();
        let b = Binding::decode(&record).unwrap();
        assert_eq!(b.version.0, 7);
        assert!(matches!(b.target("iq"), Some(Target::Key(k)) if k.as_str() == "radio/iq"));
        assert!(matches!(b.target("audio"), Some(Target::Key(k)) if k.as_str() == "radio/audio"));
        assert!(binding::record(b"image", 1, &["iq".to_string()]).is_err());
        assert!(binding::record(b"image", 1, &["iq=sys/x".to_string()]).is_err());
        assert!(binding::record(b"image", 1, &["BAD NAME=a/b".to_string()]).is_err());
    }

    #[test]
    fn simulator_lines_are_parsed() {
        let m = simlog::parse("[   120 ms] publish radio/audio 0x0102ff").unwrap();
        assert_eq!(
            (m.time_ms, m.reply, m.key.as_str()),
            (120, false, "radio/audio")
        );
        assert_eq!(m.data, [1, 2, 0xff]);
        let m = simlog::parse("[     0 ms] sdr_payload reply app/sdr/state 0100").unwrap();
        assert_eq!((m.reply, m.data), (true, vec![1, 0]));
        let m = simlog::parse("[     5 ms] reply app/x -").unwrap();
        assert!(m.data.is_empty());
        let m = simlog::parse("[     5 ms] publish app/text hello world").unwrap();
        assert_eq!(m.data, b"hello world");
        for other in [
            "loaded x.wasm",
            "[     0 ms] log sdr: started",
            "[     0 ms] gpio 2 = low",
            "[ x ms] publish a/b 0x00",
            "[     5 ms] reply app/x zz",
            // A sign is not a hex digit (found by fuzz/simlog_parse).
            "[     5 ms] reply app/x +f+f",
        ] {
            assert_eq!(simlog::parse(other), None, "{other}");
        }
        // Nor in a publication: `0x-1` is text, not the byte 0x01.
        let m = simlog::parse("[     5 ms] publish app/x 0x-1").unwrap();
        assert_eq!(m.data, b"0x-1");
    }

    fn batch(first: u64, channels: u8, values: &[i16]) -> Vec<u8> {
        let h = BatchHeader {
            kind: SensorKind::Microphone,
            format: SampleFormat::I16,
            channels,
            rate_hz: 8000,
            first_index: first,
            timestamp_us: 0,
            count: (values.len() / usize::from(channels)) as u16,
            range: 0,
            scale: 0,
        };
        let mut out = [0u8; 512];
        let n = encode_i16(&h, values, &mut out).unwrap();
        out[..n].to_vec()
    }

    #[test]
    fn a_stream_is_reassembled_and_gaps_are_counted() {
        let mut s = analysis::Stream::default();
        s.push(&batch(0, 1, &[1, 2, 3, 4]));
        s.push(&batch(4, 1, &[5, 6]));
        s.push(&batch(10, 1, &[7]));
        s.push(b"junk");
        assert_eq!((s.batches, s.malformed, s.lost), (3, 1, 4));
        assert_eq!((s.rate_hz, s.channels, s.samples.len()), (8000, 1, 7));
        let mut iq = analysis::Stream::default();
        iq.push(&batch(0, 2, &[16384, -16384, 0, 0]));
        assert_eq!(iq.samples, [(0.5, -0.5), (0.0, 0.0)]);
    }

    #[test]
    fn the_strongest_tone_is_found_with_its_level_and_snr() {
        let rate = 8000u32;
        let real: Vec<(f64, f64)> = (0..8000)
            .map(|k| {
                let t = k as f64 / 8000.0;
                let tone = 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin();
                let spur = 0.005 * (2.0 * std::f64::consts::PI * 2300.0 * t).sin();
                (tone + spur, 0.0)
            })
            .collect();
        let t = analysis::strongest_tone(&real, rate, false, 50.0).unwrap();
        assert_eq!(t.freq_hz, 1000.0);
        assert!((t.level_dbfs + 6.02).abs() < 0.1, "{}", t.level_dbfs);
        assert!((t.snr_db - 40.0).abs() < 0.5, "{}", t.snr_db);

        let complex: Vec<(f64, f64)> = (0..8000)
            .map(|k| {
                let p = -2.0 * std::f64::consts::PI * 1500.0 * k as f64 / 8000.0;
                (0.25 * p.cos(), 0.25 * p.sin())
            })
            .collect();
        let t = analysis::strongest_tone(&complex, rate, true, 0.0).unwrap();
        assert_eq!(t.freq_hz, -1500.0);
        assert!((t.level_dbfs + 12.04).abs() < 0.1);
        assert!(t.snr_db > 80.0);
        assert_eq!(
            analysis::strongest_tone(&complex[..10], rate, true, 0.0),
            None
        );
    }
}
