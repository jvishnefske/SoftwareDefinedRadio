//! Control API of the SDR transceiver payload: keys, messages and codec.
//!
//! This crate is the one place the wire schema is defined. The payload
//! serves it, clients (host tools, the browser front end, another payload)
//! build and parse messages with it, and `docs/api.md` describes the same
//! bytes for clients written without it.
//!
//! # Codec
//!
//! Fixed-layout little-endian records, written and read by hand like the
//! middleware's own wire formats (sample batches, the manifest, bindings).
//! A payload has no heap, which rules out protobuf through `prost`
//! (it needs `alloc`); fixed offsets also let a client decode a record
//! with one `struct.unpack` or a `DataView`.
//!
//! # Versioning
//!
//! Every request, reply and publication starts with [`API_VERSION`].
//! Within a version, records only grow at the end: a decoder accepts a
//! longer record and reads the prefix it knows, so a newer payload keeps
//! working with an older client. Anything else (a field changing meaning
//! or size, a command code reused) is a new `API_VERSION`; the payload
//! answers a request of another version with [`Status::BadVersion`].
//!
//! # Shape of a call
//!
//! * request: `[API_VERSION][command code][arguments]` on [`keys::SET`];
//!   the read keys ([`keys::INFO`], [`keys::STATE`], [`keys::METERS`])
//!   take an empty body (or one that starts with `API_VERSION`).
//! * reply: `[API_VERSION][status][record]`; the record is present only
//!   with [`Status::Ok`].
//! * publication: `[API_VERSION][record]`.
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

#[cfg(test)]
extern crate std;

/// Version of the wire schema; the first byte of every message.
pub const API_VERSION: u8 = 1;

/// Longest text of one [`Command::CwText`].
pub const MAX_CW_TEXT: usize = 48;

/// Bins of a spectrum frame.
pub const SPECTRUM_BINS: usize = 64;

/// The keys the payload serves and publishes on.
pub mod keys {
    /// Request: static facts about the payload ([`Info`](crate::Info)).
    pub const INFO: &str = "app/sdr/info";
    /// Request: the radio's state ([`State`](crate::State)).
    pub const STATE: &str = "app/sdr/state";
    /// Request: the meters ([`Meters`](crate::Meters)).
    pub const METERS: &str = "app/sdr/meters";
    /// Request: one [`Command`](crate::Command); answers the new
    /// [`State`](crate::State).
    pub const SET: &str = "app/sdr/set";
    /// Request: Kenwood TS-480 CAT text (`FA00007074000;MD2;`); answers
    /// the CAT response text.
    pub const CAT: &str = "app/sdr/cat";
    /// Publication: [`State`](crate::State), on every change and once a
    /// second.
    pub const STATUS: &str = "app/sdr/status";
    /// Publication: [`Meters`](crate::Meters), five times a second.
    pub const METER: &str = "app/sdr/meter";

    /// Every served key, in the order the payload registers them.
    pub const SERVED: [&str; 5] = [INFO, STATE, METERS, SET, CAT];
}

/// The names of the payload's stream channels (`mw.channels`).
pub mod channels {
    /// In: baseband I/Q from the sampling mixer.
    pub const IQ: &str = "iq";
    /// Out: demodulated audio.
    pub const AUDIO: &str = "audio";
    /// In: microphone or data-mode audio to transmit.
    pub const TX_AUDIO: &str = "tx_audio";
    /// Out: baseband I/Q for the exciter.
    pub const TX_IQ: &str = "tx_iq";
    /// Out: spectrum frames ([`SpectrumHeader`](crate::SpectrumHeader)).
    pub const SPECTRUM: &str = "spectrum";
}

/// Why a message could not be encoded or decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecError {
    /// The output buffer is too small.
    BufferTooSmall,
    /// The message is shorter than its record.
    Truncated,
    /// The message is of another [`API_VERSION`].
    Version,
    /// A code (status, mode, command) this version does not define.
    UnknownCode,
    /// A text longer than [`MAX_CW_TEXT`].
    TooLong,
}

/// Outcome of a request; the second byte of every reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    /// Done; the record follows.
    Ok = 0,
    /// The request is of another [`API_VERSION`].
    BadVersion = 1,
    /// The request is shorter than its command needs.
    BadLength = 2,
    /// The command code is not defined in this version.
    UnknownCommand = 3,
    /// An argument is outside its range (a frequency outside 3.5–21.45
    /// MHz, an undefined mode code, a speed outside 5–50 WPM).
    OutOfRange = 4,
    /// The radio cannot do this now (transmit outside an amateur band,
    /// transmit while inhibited by SWR, keying outside CW).
    Refused = 5,
    /// The hardware did not accept it (the synthesizer did not answer).
    Hardware = 6,
}

impl Status {
    /// The status of a code.
    #[must_use]
    pub const fn from_u8(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Ok,
            1 => Self::BadVersion,
            2 => Self::BadLength,
            3 => Self::UnknownCommand,
            4 => Self::OutOfRange,
            5 => Self::Refused,
            6 => Self::Hardware,
            _ => return None,
        })
    }
}

macro_rules! code_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $code:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(u8)]
        pub enum $name {
            $($(#[$vmeta])* $variant = $code),+
        }

        impl $name {
            /// Every value, in code order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The value of a wire code.
            #[must_use]
            pub const fn from_u8(code: u8) -> Option<Self> {
                match code {
                    $($code => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

code_enum! {
    /// Modulation.
    Mode {
        /// Lower sideband.
        Lsb = 0,
        /// Upper sideband.
        Usb = 1,
        /// CW, received on the upper side.
        Cw = 2,
        /// CW, received on the lower side.
        CwR = 3,
        /// Amplitude modulation.
        Am = 4,
        /// Narrow frequency modulation.
        Fm = 5,
    }
}

code_enum! {
    /// AGC speed.
    AgcMode {
        /// No AGC: unity gain.
        Off = 0,
        /// 2 ms attack, 100 ms decay.
        Fast = 1,
        /// 10 ms attack, 500 ms decay.
        Medium = 2,
        /// 50 ms attack, 2 s decay.
        Slow = 3,
    }
}

code_enum! {
    /// Keyer mode.
    KeyerMode {
        /// Straight key: the dit paddle keys directly.
        Straight = 0,
        /// Iambic mode A.
        IambicA = 1,
        /// Iambic mode B.
        IambicB = 2,
        /// Semi-automatic: automatic dits, manual dahs.
        Bug = 3,
        /// Ultimatic: the last paddle pressed wins.
        Ultimatic = 4,
    }
}

code_enum! {
    /// Amateur band.
    Band {
        /// 80 m, 3.5–4.0 MHz.
        M80 = 0,
        /// 40 m, 7.0–7.3 MHz.
        M40 = 1,
        /// 30 m, 10.1–10.15 MHz.
        M30 = 2,
        /// 20 m, 14.0–14.35 MHz.
        M20 = 3,
        /// 17 m, 18.068–18.168 MHz.
        M17 = 4,
        /// 15 m, 21.0–21.45 MHz.
        M15 = 5,
    }
}

code_enum! {
    /// Where the transmit sequencer is.
    TxState {
        /// Receiving.
        Rx = 0,
        /// T/R relay switching towards transmit.
        SwitchingToTx = 1,
        /// Transmitting.
        Tx = 2,
        /// PA off, relay switching back.
        SwitchingToRx = 3,
        /// Transmit refused: SWR above 5:1, or inhibited.
        Inhibited = 4,
    }
}

/// [`State::band`] when the frequency is outside every amateur band.
pub const BAND_NONE: u8 = 0xFF;

/// Bits of [`State::flags`].
pub mod flags {
    /// Transmit is requested (PTT).
    pub const PTT: u16 = 1 << 0;
    /// The CW key is down.
    pub const KEY_DOWN: u16 = 1 << 1;
    /// The Si5351 answered on I2C and is programmed.
    pub const SYNTH: u16 = 1 << 2;
    /// An I/Q batch arrived within the last second.
    pub const IQ_LIVE: u16 = 1 << 3;
    /// The transmitter cut power or tripped on SWR since the last PTT.
    pub const SWR_TRIP: u16 = 1 << 4;
    /// RIT is on ([`State::rit_hz`](crate::State::rit_hz) is not 0).
    pub const RIT: u16 = 1 << 5;
    /// A transmit audio batch arrived within the last second.
    pub const TX_AUDIO_LIVE: u16 = 1 << 6;
    /// The `audio` channel is bound.
    pub const AUDIO_BOUND: u16 = 1 << 7;
    /// The `tx_iq` channel is bound.
    pub const TX_IQ_BOUND: u16 = 1 << 8;
    /// The `spectrum` channel is bound.
    pub const SPECTRUM_BOUND: u16 = 1 << 9;
    /// The T/R, PA and SWR pins opened (a board with the radio's wiring).
    pub const FRONT_END: u16 = 1 << 10;
}

/// Bits of [`Meters::flags`].
pub mod meter_flags {
    /// [`Meters::swr_x100`](crate::Meters::swr_x100) and the power fields
    /// were measured (transmitting, with the SWR bridge readable).
    pub const SWR_VALID: u8 = 1 << 0;
    /// The receive audio reached full scale since the last report.
    pub const AUDIO_CLIP: u8 = 1 << 1;
    /// An I/Q sample reached full scale since the last report.
    pub const IQ_CLIP: u8 = 1 << 2;
}

struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl<'a> Writer<'a> {
    fn new(out: &'a mut [u8]) -> Self {
        Writer { out, at: 0 }
    }

    fn bytes(&mut self, data: &[u8]) -> Result<(), CodecError> {
        let end = self.at + data.len();
        self.out
            .get_mut(self.at..end)
            .ok_or(CodecError::BufferTooSmall)?
            .copy_from_slice(data);
        self.at = end;
        Ok(())
    }

    fn u8(&mut self, v: u8) -> Result<(), CodecError> {
        self.bytes(&[v])
    }

    fn u16(&mut self, v: u16) -> Result<(), CodecError> {
        self.bytes(&v.to_le_bytes())
    }

    fn i16(&mut self, v: i16) -> Result<(), CodecError> {
        self.bytes(&v.to_le_bytes())
    }

    fn u32(&mut self, v: u32) -> Result<(), CodecError> {
        self.bytes(&v.to_le_bytes())
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, at: 0 }
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], CodecError> {
        let end = self.at + N;
        let bytes = self.data.get(self.at..end).ok_or(CodecError::Truncated)?;
        self.at = end;
        let mut out = [0u8; N];
        out.copy_from_slice(bytes);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, CodecError> {
        self.take::<1>().map(|b| b[0])
    }

    fn u16(&mut self) -> Result<u16, CodecError> {
        self.take().map(u16::from_le_bytes)
    }

    fn i16(&mut self) -> Result<i16, CodecError> {
        self.take().map(i16::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32, CodecError> {
        self.take().map(u32::from_le_bytes)
    }

    fn rest(&self) -> &'a [u8] {
        self.data.get(self.at..).unwrap_or(&[])
    }
}

/// One setting or action, the body of a request on [`keys::SET`].
///
/// On the wire: `[API_VERSION][code][arguments]`, integers little-endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command<'a> {
    /// Code 1, `u32`: dial frequency in Hz, 3 500 000–21 450 000.
    Frequency(u32),
    /// Code 2, `u8`: modulation. The bandwidth becomes the mode's default.
    Mode(Mode),
    /// Code 3, `u16`: filter bandwidth in Hz, 50–12 000.
    Bandwidth(u16),
    /// Code 4, `u8`: AGC speed.
    Agc(AgcMode),
    /// Code 5, three `u16`: custom AGC attack, decay and hang times in ms
    /// (attack and decay 1–10 000, hang 0–10 000). The reported
    /// [`AgcMode`] does not change.
    AgcTiming {
        /// Attack time constant in ms.
        attack_ms: u16,
        /// Decay time constant in ms.
        decay_ms: u16,
        /// Hold time before the decay starts, in ms.
        hang_ms: u16,
    },
    /// Code 6, `u8`: volume, 0–100.
    Volume(u8),
    /// Code 7, `u8` 0 or 1: transmit request.
    Ptt(bool),
    /// Code 8, `u8`: transmit power in percent of 5 W, 0–100. While
    /// transmitting it applies from the next transmission.
    Power(u8),
    /// Code 9, `u8`: keyer speed in words per minute, 5–50.
    KeyerSpeed(u8),
    /// Code 10, `u8`: keyer mode.
    KeyerMode(KeyerMode),
    /// Code 11, `u16`: CW pitch in Hz, 300–1200.
    CwPitch(u16),
    /// Code 12, `u8`: go to a band (its lower edge)
    /// in the band's usual sideband.
    Band(Band),
    /// Code 13, `i16`: receive offset in Hz, −9999–9999; 0 turns RIT off.
    Rit(i16),
    /// Code 14, `u8`: spectrum frames per second, 0–20; 0 stops them.
    SpectrumRate(u8),
    /// Code 15, `u8` 0 or 1: straight key up or down (CW only; keys the
    /// transmitter with the semi break-in delay).
    Key(bool),
    /// Code 16, 1–[`MAX_CW_TEXT`] ASCII bytes: text to send as Morse at
    /// the keyer speed. Refused while text is still being sent.
    CwText(&'a [u8]),
    /// Code 17, `u8 u8 u32`: where the Si5351 is: I2C bus, 7-bit address
    /// and crystal frequency in Hz (25 or 27 MHz). Reprograms it.
    Synth {
        /// I2C bus number.
        bus: u8,
        /// 7-bit I2C address.
        address: u8,
        /// Crystal frequency in Hz.
        xtal_hz: u32,
    },
}

impl<'a> Command<'a> {
    /// The command's wire code.
    #[must_use]
    pub const fn code(&self) -> u8 {
        match self {
            Command::Frequency(_) => 1,
            Command::Mode(_) => 2,
            Command::Bandwidth(_) => 3,
            Command::Agc(_) => 4,
            Command::AgcTiming { .. } => 5,
            Command::Volume(_) => 6,
            Command::Ptt(_) => 7,
            Command::Power(_) => 8,
            Command::KeyerSpeed(_) => 9,
            Command::KeyerMode(_) => 10,
            Command::CwPitch(_) => 11,
            Command::Band(_) => 12,
            Command::Rit(_) => 13,
            Command::SpectrumRate(_) => 14,
            Command::Key(_) => 15,
            Command::CwText(_) => 16,
            Command::Synth { .. } => 17,
        }
    }

    /// Writes the request body into `out`; its length.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut w = Writer::new(out);
        w.u8(API_VERSION)?;
        w.u8(self.code())?;
        match *self {
            Command::Frequency(hz) => w.u32(hz)?,
            Command::Mode(m) => w.u8(m as u8)?,
            Command::Bandwidth(hz) | Command::CwPitch(hz) => w.u16(hz)?,
            Command::Agc(m) => w.u8(m as u8)?,
            Command::AgcTiming {
                attack_ms,
                decay_ms,
                hang_ms,
            } => {
                w.u16(attack_ms)?;
                w.u16(decay_ms)?;
                w.u16(hang_ms)?;
            }
            Command::Volume(v) | Command::Power(v) | Command::KeyerSpeed(v) => w.u8(v)?,
            Command::SpectrumRate(v) => w.u8(v)?,
            Command::Ptt(on) | Command::Key(on) => w.u8(u8::from(on))?,
            Command::KeyerMode(m) => w.u8(m as u8)?,
            Command::Band(b) => w.u8(b as u8)?,
            Command::Rit(hz) => w.i16(hz)?,
            Command::CwText(text) => {
                if text.is_empty() || text.len() > MAX_CW_TEXT {
                    return Err(CodecError::TooLong);
                }
                w.bytes(text)?;
            }
            Command::Synth {
                bus,
                address,
                xtal_hz,
            } => {
                w.u8(bus)?;
                w.u8(address)?;
                w.u32(xtal_hz)?;
            }
        }
        Ok(w.at)
    }

    /// Reads a request body. The error is the [`Status`] to answer:
    /// `BadVersion`, `BadLength`, `UnknownCommand`, or `OutOfRange` for a
    /// code of an enumeration that is not defined. Ranges of numbers are
    /// the radio's to check.
    pub fn decode(body: &'a [u8]) -> Result<Self, Status> {
        let mut r = Reader::new(body);
        let short = |_| Status::BadLength;
        if r.u8().map_err(short)? != API_VERSION {
            return Err(Status::BadVersion);
        }
        let code = r.u8().map_err(short)?;
        let flag = |v: u8| match v {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Status::OutOfRange),
        };
        Ok(match code {
            1 => Command::Frequency(r.u32().map_err(short)?),
            2 => Command::Mode(Mode::from_u8(r.u8().map_err(short)?).ok_or(Status::OutOfRange)?),
            3 => Command::Bandwidth(r.u16().map_err(short)?),
            4 => Command::Agc(AgcMode::from_u8(r.u8().map_err(short)?).ok_or(Status::OutOfRange)?),
            5 => Command::AgcTiming {
                attack_ms: r.u16().map_err(short)?,
                decay_ms: r.u16().map_err(short)?,
                hang_ms: r.u16().map_err(short)?,
            },
            6 => Command::Volume(r.u8().map_err(short)?),
            7 => Command::Ptt(flag(r.u8().map_err(short)?)?),
            8 => Command::Power(r.u8().map_err(short)?),
            9 => Command::KeyerSpeed(r.u8().map_err(short)?),
            10 => Command::KeyerMode(
                KeyerMode::from_u8(r.u8().map_err(short)?).ok_or(Status::OutOfRange)?,
            ),
            11 => Command::CwPitch(r.u16().map_err(short)?),
            12 => Command::Band(Band::from_u8(r.u8().map_err(short)?).ok_or(Status::OutOfRange)?),
            13 => Command::Rit(r.i16().map_err(short)?),
            14 => Command::SpectrumRate(r.u8().map_err(short)?),
            15 => Command::Key(flag(r.u8().map_err(short)?)?),
            16 => {
                let text = r.rest();
                if text.is_empty() {
                    return Err(Status::BadLength);
                }
                if text.len() > MAX_CW_TEXT {
                    return Err(Status::OutOfRange);
                }
                Command::CwText(text)
            }
            17 => Command::Synth {
                bus: r.u8().map_err(short)?,
                address: r.u8().map_err(short)?,
                xtal_hz: r.u32().map_err(short)?,
            },
            _ => return Err(Status::UnknownCommand),
        })
    }
}

/// The radio's state: the record of [`keys::STATE`], [`keys::SET`] and
/// [`keys::STATUS`]. [`State::LEN`] bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// Offset 0, `u8`: modulation.
    pub mode: Mode,
    /// Offset 1, `u8`: band code, or [`BAND_NONE`].
    pub band: u8,
    /// Offset 2, `u8`: transmit sequencer state.
    pub tx_state: TxState,
    /// Offset 3, `u8`: AGC speed.
    pub agc: AgcMode,
    /// Offset 4, `u32`: dial frequency in Hz.
    pub frequency_hz: u32,
    /// Offset 8, `u32`: local oscillator frequency in Hz as programmed
    /// (the dial frequency moved by RIT and, in CW receive, by the pitch).
    pub lo_hz: u32,
    /// Offset 12, `u16`: filter bandwidth in Hz.
    pub bandwidth_hz: u16,
    /// Offset 14, `u16`: CW pitch in Hz.
    pub cw_pitch_hz: u16,
    /// Offset 16, `u8`: volume, 0–100.
    pub volume: u8,
    /// Offset 17, `u8`: requested transmit power in percent.
    pub power: u8,
    /// Offset 18, `u8`: power in effect (reduced on high SWR).
    pub actual_power: u8,
    /// Offset 19, `u8`: keyer mode.
    pub keyer_mode: KeyerMode,
    /// Offset 20, `u8`: keyer speed in WPM.
    pub keyer_wpm: u8,
    /// Offset 21, `u8`: spectrum frames per second; 0 = off.
    pub spectrum_fps: u8,
    /// Offset 22, `u16`: [`flags`].
    pub flags: u16,
    /// Offset 24, `i16`: RIT offset in Hz; 0 = off.
    pub rit_hz: i16,
    /// Offset 26, `u16`: CW text bytes still to be sent.
    pub cw_pending: u16,
    /// Offset 28, `u32`: sample rate of the I/Q stream in Hz as last
    /// seen; 0 before the first batch.
    pub sample_rate_hz: u32,
    /// Offset 32, `u32`: counts state changes; a client that missed
    /// publications sees it jump.
    pub seq: u32,
}

impl State {
    /// Encoded length of this version's record.
    pub const LEN: usize = 36;

    /// Writes the record into `out`; its length.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut w = Writer::new(out);
        w.u8(self.mode as u8)?;
        w.u8(self.band)?;
        w.u8(self.tx_state as u8)?;
        w.u8(self.agc as u8)?;
        w.u32(self.frequency_hz)?;
        w.u32(self.lo_hz)?;
        w.u16(self.bandwidth_hz)?;
        w.u16(self.cw_pitch_hz)?;
        w.u8(self.volume)?;
        w.u8(self.power)?;
        w.u8(self.actual_power)?;
        w.u8(self.keyer_mode as u8)?;
        w.u8(self.keyer_wpm)?;
        w.u8(self.spectrum_fps)?;
        w.u16(self.flags)?;
        w.i16(self.rit_hz)?;
        w.u16(self.cw_pending)?;
        w.u32(self.sample_rate_hz)?;
        w.u32(self.seq)?;
        Ok(w.at)
    }

    /// Reads a record; bytes after [`State::LEN`] are ignored.
    pub fn decode(record: &[u8]) -> Result<Self, CodecError> {
        let mut r = Reader::new(record);
        Ok(State {
            mode: Mode::from_u8(r.u8()?).ok_or(CodecError::UnknownCode)?,
            band: r.u8()?,
            tx_state: TxState::from_u8(r.u8()?).ok_or(CodecError::UnknownCode)?,
            agc: AgcMode::from_u8(r.u8()?).ok_or(CodecError::UnknownCode)?,
            frequency_hz: r.u32()?,
            lo_hz: r.u32()?,
            bandwidth_hz: r.u16()?,
            cw_pitch_hz: r.u16()?,
            volume: r.u8()?,
            power: r.u8()?,
            actual_power: r.u8()?,
            keyer_mode: KeyerMode::from_u8(r.u8()?).ok_or(CodecError::UnknownCode)?,
            keyer_wpm: r.u8()?,
            spectrum_fps: r.u8()?,
            flags: r.u16()?,
            rit_hz: r.i16()?,
            cw_pending: r.u16()?,
            sample_rate_hz: r.u32()?,
            seq: r.u32()?,
        })
    }
}

/// The meters: the record of [`keys::METERS`] and [`keys::METER`].
/// [`Meters::LEN`] bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Meters {
    /// Offset 0, `u8`: S-meter, 0–9. Not calibrated to dBm: S9 is 26 dB
    /// below the converter's full scale, 6 dB per unit.
    pub s_units: u8,
    /// Offset 1, `u8`: dB above S9.
    pub db_over_s9: u8,
    /// Offset 2, `u8`: [`meter_flags`].
    pub flags: u8,
    /// Offset 3, `u8`: 0.
    pub reserved: u8,
    /// Offset 4, `i16`: power in the passband, tenths of a dB relative to
    /// full scale.
    pub signal_dbfs_x10: i16,
    /// Offset 6, `i16`: AGC gain in tenths of a dB.
    pub agc_gain_db_x10: i16,
    /// Offset 8, `u16`: SWR times 100 (150 = 1.5:1; 9999 = open or short).
    pub swr_x100: u16,
    /// Offset 10, `u16`: forward power, raw 12-bit bridge reading.
    pub forward_raw: u16,
    /// Offset 12, `u16`: reflected power, raw 12-bit bridge reading.
    pub reflected_raw: u16,
    /// Offset 14, `u16`: largest receive audio magnitude since the last
    /// report, 0–32767.
    pub audio_peak: u16,
    /// Offset 16, `u32`: I/Q batches processed.
    pub iq_batches: u32,
    /// Offset 20, `u32`: I/Q samples lost (gaps in the batches' indices).
    pub iq_lost: u32,
    /// Offset 24, `u32`: audio batches published.
    pub audio_batches: u32,
    /// Offset 28, `u32`: messages dropped: malformed batches received and
    /// publications the node refused.
    pub dropped: u32,
}

impl Meters {
    /// Encoded length of this version's record.
    pub const LEN: usize = 32;

    /// Writes the record into `out`; its length.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut w = Writer::new(out);
        w.u8(self.s_units)?;
        w.u8(self.db_over_s9)?;
        w.u8(self.flags)?;
        w.u8(self.reserved)?;
        w.i16(self.signal_dbfs_x10)?;
        w.i16(self.agc_gain_db_x10)?;
        w.u16(self.swr_x100)?;
        w.u16(self.forward_raw)?;
        w.u16(self.reflected_raw)?;
        w.u16(self.audio_peak)?;
        w.u32(self.iq_batches)?;
        w.u32(self.iq_lost)?;
        w.u32(self.audio_batches)?;
        w.u32(self.dropped)?;
        Ok(w.at)
    }

    /// Reads a record; bytes after [`Meters::LEN`] are ignored.
    pub fn decode(record: &[u8]) -> Result<Self, CodecError> {
        let mut r = Reader::new(record);
        Ok(Meters {
            s_units: r.u8()?,
            db_over_s9: r.u8()?,
            flags: r.u8()?,
            reserved: r.u8()?,
            signal_dbfs_x10: r.i16()?,
            agc_gain_db_x10: r.i16()?,
            swr_x100: r.u16()?,
            forward_raw: r.u16()?,
            reflected_raw: r.u16()?,
            audio_peak: r.u16()?,
            iq_batches: r.u32()?,
            iq_lost: r.u32()?,
            audio_batches: r.u32()?,
            dropped: r.u32()?,
        })
    }
}

/// Static facts about the payload: the record of [`keys::INFO`].
/// [`Info::LEN`] bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    /// Offset 0, three `u8`: payload version, major, minor, patch.
    pub version: [u8; 3],
    /// Offset 3, `u8`: bins of a spectrum frame.
    pub spectrum_bins: u8,
    /// Offset 4, `u16`: modes offered, bit `n` for [`Mode`] code `n`.
    pub modes: u16,
    /// Offset 6, `u8`: longest [`Command::CwText`].
    pub max_cw_text: u8,
    /// Offset 7, `u8`: highest command code understood.
    pub max_command: u8,
    /// Offset 8, `u32`: lowest dial frequency in Hz.
    pub min_frequency_hz: u32,
    /// Offset 12, `u32`: highest dial frequency in Hz.
    pub max_frequency_hz: u32,
    /// Offset 16, 16 bytes: ASCII name, zero padded.
    pub name: [u8; 16],
}

impl Info {
    /// Encoded length of this version's record.
    pub const LEN: usize = 32;

    /// Writes the record into `out`; its length.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut w = Writer::new(out);
        w.bytes(&self.version)?;
        w.u8(self.spectrum_bins)?;
        w.u16(self.modes)?;
        w.u8(self.max_cw_text)?;
        w.u8(self.max_command)?;
        w.u32(self.min_frequency_hz)?;
        w.u32(self.max_frequency_hz)?;
        w.bytes(&self.name)?;
        Ok(w.at)
    }

    /// Reads a record; bytes after [`Info::LEN`] are ignored.
    pub fn decode(record: &[u8]) -> Result<Self, CodecError> {
        let mut r = Reader::new(record);
        Ok(Info {
            version: r.take()?,
            spectrum_bins: r.u8()?,
            modes: r.u16()?,
            max_cw_text: r.u8()?,
            max_command: r.u8()?,
            min_frequency_hz: r.u32()?,
            max_frequency_hz: r.u32()?,
            name: r.take()?,
        })
    }

    /// The name without its padding.
    #[must_use]
    pub fn name(&self) -> &str {
        let end = self.name.iter().position(|b| *b == 0).unwrap_or(16);
        core::str::from_utf8(self.name.get(..end).unwrap_or(&[])).unwrap_or("")
    }
}

/// Header of a message on the `spectrum` channel; [`SPECTRUM_BINS`] bin
/// bytes follow it. [`SpectrumHeader::LEN`] bytes.
///
/// Bin `k` covers `center_hz + (k - bins / 2) * span_hz / bins`; its value
/// `v` is `-127.5 + v / 2` dB relative to the converter's full scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpectrumHeader {
    /// Offset 1, `u8`: bit 0 set while transmitting (the frame then shows
    /// the transmitted baseband).
    pub flags: u8,
    /// Offset 2, `u8`: number of bins that follow.
    pub bins: u8,
    /// Offset 4, `u32`: frequency of the centre bin in Hz (the local
    /// oscillator).
    pub center_hz: u32,
    /// Offset 8, `u32`: width of the frame in Hz (the I/Q sample rate).
    pub span_hz: u32,
    /// Offset 12, `u32`: frame counter.
    pub seq: u32,
}

impl SpectrumHeader {
    /// Encoded length, version byte included.
    pub const LEN: usize = 16;

    /// Writes `[API_VERSION]` and the header into `out`; its length.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, CodecError> {
        let mut w = Writer::new(out);
        w.u8(API_VERSION)?;
        w.u8(self.flags)?;
        w.u8(self.bins)?;
        w.u8(0)?;
        w.u32(self.center_hz)?;
        w.u32(self.span_hz)?;
        w.u32(self.seq)?;
        Ok(w.at)
    }

    /// Reads a spectrum message: the header and its bins.
    pub fn decode(message: &[u8]) -> Result<(Self, &[u8]), CodecError> {
        let mut r = Reader::new(message);
        if r.u8()? != API_VERSION {
            return Err(CodecError::Version);
        }
        let flags = r.u8()?;
        let bins = r.u8()?;
        r.u8()?;
        let header = SpectrumHeader {
            flags,
            bins,
            center_hz: r.u32()?,
            span_hz: r.u32()?,
            seq: r.u32()?,
        };
        let data = r
            .rest()
            .get(..usize::from(bins))
            .ok_or(CodecError::Truncated)?;
        Ok((header, data))
    }
}

/// Writes a reply `[API_VERSION][status][record]` into `out`; its length.
pub fn encode_reply(status: Status, record: &[u8], out: &mut [u8]) -> Result<usize, CodecError> {
    let mut w = Writer::new(out);
    w.u8(API_VERSION)?;
    w.u8(status as u8)?;
    w.bytes(record)?;
    Ok(w.at)
}

/// Splits a reply into its status and record.
pub fn decode_reply(reply: &[u8]) -> Result<(Status, &[u8]), CodecError> {
    let mut r = Reader::new(reply);
    if r.u8()? != API_VERSION {
        return Err(CodecError::Version);
    }
    let status = Status::from_u8(r.u8()?).ok_or(CodecError::UnknownCode)?;
    Ok((status, r.rest()))
}

/// Writes a publication `[API_VERSION][record]` into `out`; its length.
pub fn encode_publication(record: &[u8], out: &mut [u8]) -> Result<usize, CodecError> {
    let mut w = Writer::new(out);
    w.u8(API_VERSION)?;
    w.bytes(record)?;
    Ok(w.at)
}

/// The record of a publication.
pub fn decode_publication(message: &[u8]) -> Result<&[u8], CodecError> {
    let mut r = Reader::new(message);
    if r.u8()? != API_VERSION {
        return Err(CodecError::Version);
    }
    Ok(r.rest())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn sample_state() -> State {
        State {
            mode: Mode::Usb,
            band: Band::M20 as u8,
            tx_state: TxState::Rx,
            agc: AgcMode::Medium,
            frequency_hz: 14_074_000,
            lo_hz: 14_074_000,
            bandwidth_hz: 2700,
            cw_pitch_hz: 700,
            volume: 80,
            power: 100,
            actual_power: 100,
            keyer_mode: KeyerMode::IambicB,
            keyer_wpm: 20,
            spectrum_fps: 5,
            flags: flags::SYNTH | flags::IQ_LIVE,
            rit_hz: -120,
            cw_pending: 3,
            sample_rate_hz: 48_000,
            seq: 0x0102_0304,
        }
    }

    #[test]
    fn every_command_round_trips() {
        let commands = [
            Command::Frequency(7_074_000),
            Command::Mode(Mode::CwR),
            Command::Bandwidth(500),
            Command::Agc(AgcMode::Slow),
            Command::AgcTiming {
                attack_ms: 5,
                decay_ms: 800,
                hang_ms: 250,
            },
            Command::Volume(55),
            Command::Ptt(true),
            Command::Power(40),
            Command::KeyerSpeed(28),
            Command::KeyerMode(KeyerMode::Ultimatic),
            Command::CwPitch(600),
            Command::Band(Band::M17),
            Command::Rit(-250),
            Command::SpectrumRate(10),
            Command::Key(false),
            Command::CwText(b"CQ DE W1AW"),
            Command::Synth {
                bus: 1,
                address: 0x60,
                xtal_hz: 27_000_000,
            },
        ];
        let mut codes = Vec::new();
        for c in commands {
            let mut buf = [0u8; 64];
            let n = c.encode(&mut buf).unwrap();
            assert_eq!((buf[0], buf[1]), (API_VERSION, c.code()));
            assert_eq!(Command::decode(&buf[..n]), Ok(c));
            codes.push(c.code());
        }
        assert_eq!(codes, (1..=17).collect::<Vec<u8>>());
    }

    #[test]
    fn commands_have_the_documented_bytes() {
        let mut buf = [0u8; 16];
        let n = Command::Frequency(7_074_000).encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[1, 1, 0xD0, 0xF0, 0x6B, 0x00]);
        let n = Command::Mode(Mode::Am).encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[1, 2, 4]);
        let n = Command::Rit(-2).encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[1, 13, 0xFE, 0xFF]);
        let n = Command::CwText(b"HI").encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[1, 16, b'H', b'I']);
    }

    #[test]
    fn bad_requests_name_their_status() {
        assert_eq!(Command::decode(&[]), Err(Status::BadLength));
        assert_eq!(Command::decode(&[1]), Err(Status::BadLength));
        assert_eq!(
            Command::decode(&[2, 1, 0, 0, 0, 0]),
            Err(Status::BadVersion)
        );
        assert_eq!(Command::decode(&[1, 1, 0, 0]), Err(Status::BadLength));
        assert_eq!(Command::decode(&[1, 0]), Err(Status::UnknownCommand));
        assert_eq!(Command::decode(&[1, 99, 1]), Err(Status::UnknownCommand));
        assert_eq!(Command::decode(&[1, 2, 6]), Err(Status::OutOfRange));
        assert_eq!(Command::decode(&[1, 4, 9]), Err(Status::OutOfRange));
        assert_eq!(Command::decode(&[1, 10, 5]), Err(Status::OutOfRange));
        assert_eq!(Command::decode(&[1, 12, 6]), Err(Status::OutOfRange));
        assert_eq!(Command::decode(&[1, 7, 2]), Err(Status::OutOfRange));
        assert_eq!(Command::decode(&[1, 16]), Err(Status::BadLength));
        let mut long = [b'E'; MAX_CW_TEXT + 3];
        long[0] = 1;
        long[1] = 16;
        assert_eq!(Command::decode(&long), Err(Status::OutOfRange));
        // Trailing bytes after a fixed command are ignored (forward growth).
        assert_eq!(Command::decode(&[1, 6, 50, 0xAA]), Ok(Command::Volume(50)));
    }

    #[test]
    fn encoding_checks_the_buffer_and_the_text() {
        let mut small = [0u8; 3];
        assert_eq!(
            Command::Frequency(1).encode(&mut small),
            Err(CodecError::BufferTooSmall)
        );
        let mut buf = [0u8; 128];
        assert_eq!(
            Command::CwText(b"").encode(&mut buf),
            Err(CodecError::TooLong)
        );
        assert_eq!(
            Command::CwText(&[b'A'; MAX_CW_TEXT + 1]).encode(&mut buf),
            Err(CodecError::TooLong)
        );
        assert_eq!(
            sample_state().encode(&mut small),
            Err(CodecError::BufferTooSmall)
        );
    }

    #[test]
    fn state_round_trips_at_its_documented_offsets() {
        let s = sample_state();
        let mut buf = [0u8; 64];
        let n = s.encode(&mut buf).unwrap();
        assert_eq!(n, State::LEN);
        assert_eq!(State::decode(&buf[..n]), Ok(s));
        assert_eq!(buf[0], Mode::Usb as u8);
        assert_eq!(
            u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            14_074_000
        );
        assert_eq!(u16::from_le_bytes(buf[12..14].try_into().unwrap()), 2700);
        assert_eq!(u16::from_le_bytes(buf[22..24].try_into().unwrap()), s.flags);
        assert_eq!(i16::from_le_bytes(buf[24..26].try_into().unwrap()), -120);
        assert_eq!(u32::from_le_bytes(buf[28..32].try_into().unwrap()), 48_000);
        assert_eq!(&buf[32..36], &[4, 3, 2, 1]);
        // A longer record (a later minor version) still decodes.
        assert_eq!(State::decode(&buf[..n + 7]), Ok(s));
        assert_eq!(State::decode(&buf[..n - 1]), Err(CodecError::Truncated));
        buf[0] = 77;
        assert_eq!(State::decode(&buf[..n]), Err(CodecError::UnknownCode));
    }

    #[test]
    fn meters_round_trip_at_their_documented_offsets() {
        let m = Meters {
            s_units: 7,
            db_over_s9: 0,
            flags: meter_flags::SWR_VALID,
            reserved: 0,
            signal_dbfs_x10: -385,
            agc_gain_db_x10: 212,
            swr_x100: 150,
            forward_raw: 3000,
            reflected_raw: 120,
            audio_peak: 16_000,
            iq_batches: 400,
            iq_lost: 120,
            audio_batches: 399,
            dropped: 1,
        };
        let mut buf = [0u8; 40];
        let n = m.encode(&mut buf).unwrap();
        assert_eq!(n, Meters::LEN);
        assert_eq!(Meters::decode(&buf[..n]), Ok(m));
        assert_eq!(i16::from_le_bytes(buf[4..6].try_into().unwrap()), -385);
        assert_eq!(u16::from_le_bytes(buf[8..10].try_into().unwrap()), 150);
        assert_eq!(u32::from_le_bytes(buf[28..32].try_into().unwrap()), 1);
        assert_eq!(Meters::decode(&buf[..31]), Err(CodecError::Truncated));
        assert_eq!(Meters::default().s_units, 0);
    }

    #[test]
    fn info_round_trips_and_names_itself() {
        let mut name = [0u8; 16];
        name[..7].copy_from_slice(b"sdr-trx");
        let i = Info {
            version: [0, 2, 0],
            spectrum_bins: SPECTRUM_BINS as u8,
            modes: 0x3F,
            max_cw_text: MAX_CW_TEXT as u8,
            max_command: 17,
            min_frequency_hz: 3_500_000,
            max_frequency_hz: 21_450_000,
            name,
        };
        let mut buf = [0u8; 40];
        let n = i.encode(&mut buf).unwrap();
        assert_eq!(n, Info::LEN);
        let back = Info::decode(&buf[..n]).unwrap();
        assert_eq!(back, i);
        assert_eq!(back.name(), "sdr-trx");
        assert_eq!(Info::decode(&buf[..10]), Err(CodecError::Truncated));
    }

    #[test]
    fn spectrum_messages_carry_their_bins() {
        let h = SpectrumHeader {
            flags: 1,
            bins: 4,
            center_hz: 7_074_000,
            span_hz: 48_000,
            seq: 9,
        };
        let mut msg = [0u8; 20];
        assert_eq!(h.encode(&mut msg), Ok(SpectrumHeader::LEN));
        msg[16..20].copy_from_slice(&[10, 20, 30, 40]);
        assert_eq!(
            SpectrumHeader::decode(&msg),
            Ok((h, &[10u8, 20, 30, 40][..]))
        );
        assert_eq!(
            SpectrumHeader::decode(&msg[..18]),
            Err(CodecError::Truncated)
        );
        msg[0] = 9;
        assert_eq!(SpectrumHeader::decode(&msg), Err(CodecError::Version));
    }

    #[test]
    fn replies_and_publications_are_framed_with_the_version() {
        let mut buf = [0u8; 8];
        let n = encode_reply(Status::Ok, &[7, 8], &mut buf).unwrap();
        assert_eq!(&buf[..n], &[API_VERSION, 0, 7, 8]);
        assert_eq!(decode_reply(&buf[..n]), Ok((Status::Ok, &[7u8, 8][..])));
        let n = encode_reply(Status::Refused, &[], &mut buf).unwrap();
        assert_eq!(decode_reply(&buf[..n]), Ok((Status::Refused, &[][..])));
        assert_eq!(decode_reply(&[2, 0]), Err(CodecError::Version));
        assert_eq!(decode_reply(&[1, 200]), Err(CodecError::UnknownCode));
        assert_eq!(decode_reply(&[1]), Err(CodecError::Truncated));
        let n = encode_publication(&[5], &mut buf).unwrap();
        assert_eq!(decode_publication(&buf[..n]), Ok(&[5u8][..]));
        assert_eq!(decode_publication(&[3, 5]), Err(CodecError::Version));
        for code in 0..=6 {
            assert_eq!(Status::from_u8(code).map(|s| s as u8), Some(code));
        }
        assert_eq!(Status::from_u8(7), None);
    }

    #[test]
    fn code_enums_cover_their_codes() {
        assert_eq!(Mode::ALL.len(), 6);
        assert_eq!(Band::ALL.len(), 6);
        assert_eq!(TxState::ALL.len(), 5);
        for m in Mode::ALL {
            assert_eq!(Mode::from_u8(*m as u8), Some(*m));
        }
        for m in KeyerMode::ALL {
            assert_eq!(KeyerMode::from_u8(*m as u8), Some(*m));
        }
        for m in AgcMode::ALL {
            assert_eq!(AgcMode::from_u8(*m as u8), Some(*m));
        }
        assert_eq!(Mode::from_u8(6), None);
        assert_eq!(keys::SERVED.len(), 5);
    }
}
