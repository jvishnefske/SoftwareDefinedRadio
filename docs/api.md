# SDR payload: control API and streams

This document describes every byte the transceiver payload (`payload/`,
image `sdr_payload.wasm`) exchanges with the rest of a middleware system,
so that a client can be written from it alone. The same definitions exist
as code in the `sdr-api` crate (`api/src/lib.rs`), which is the single
source of the schema; the payload and the host tools use that crate.

- Control: request/response on served keys under `app/sdr/`, and two
  periodic publications.
- Streams: five named channels declared in the image and given a target
  per node by a binding (`mwctl bind`).

Schema version: `API_VERSION = 1`. Middleware ABI: 10 (pinned revision
`5151cbc7b2f82bb98667b7582066f86cfc04b98f`).

## 1. Conventions

- All integers are little-endian. `u8`/`u16`/`u32`/`i16` are fixed width.
- Records are fixed-layout: a field is at the stated byte offset.
- Why not protobuf: a payload has no heap (`no_std`, no allocator, one
  64 KiB page of memory) and `prost` needs `alloc`. The middleware's own
  wire formats (sample batches, manifest, bindings) are hand-written
  fixed layouts too. A fixed layout decodes with one `struct.unpack` or a
  `DataView`.

### Versioning

- The first byte of every request, reply and publication is
  `API_VERSION` (currently `1`).
- Within a version, records only grow at the end. A decoder must accept a
  record longer than it knows and read the prefix. New command codes may
  be added; `info.max_command` tells a client the highest one understood.
- A change of meaning or size of an existing field, or reuse of a code,
  is a new `API_VERSION`. A request with another version byte is answered
  with status `BadVersion`.

### Shape of a call

| message | bytes |
|---------|-------|
| request on `app/sdr/set` | `[version][command code][arguments]` |
| request on a read key (`info`, `state`, `meters`) | empty, or `[version]` followed by anything |
| reply | `[version][status][record]`; the record is present only with status `Ok` |
| publication | `[version][record]` |
| `app/sdr/cat` | request and reply are plain ASCII CAT text, no version byte |

A request is at most 512 bytes, a reply at most 512 bytes (middleware
`MAX_MESSAGE`).

### Status codes (second byte of a reply)

| code | name | meaning |
|------|------|---------|
| 0 | `Ok` | done; the record follows |
| 1 | `BadVersion` | the request is of another `API_VERSION` |
| 2 | `BadLength` | the request is shorter than its command needs |
| 3 | `UnknownCommand` | the command code is not defined |
| 4 | `OutOfRange` | an argument is outside its range, or an undefined enumeration code |
| 5 | `Refused` | not possible now: transmit outside an amateur band, transmit while inhibited, keying outside CW, CW text while text is still being sent, tuning out of the band while transmitting |
| 6 | `Hardware` | the hardware did not accept it (the synthesizer did not answer) |

A command that is not `Ok` changes nothing.

## 2. Keys

| key | kind | request | reply / content |
|-----|------|---------|-----------------|
| `app/sdr/info` | served | empty | `Info` record (32 bytes) |
| `app/sdr/state` | served | empty | `State` record (36 bytes) |
| `app/sdr/meters` | served | empty | `Meters` record (32 bytes) |
| `app/sdr/set` | served | one command | the new `State` record |
| `app/sdr/cat` | served | Kenwood TS-480 CAT text | CAT response text |
| `app/sdr/status` | published | | `State`, on every change (at the next 10 ms tick) and once a second |
| `app/sdr/meter` | published | | `Meters`, five times a second |

## 3. Enumerations

| type | codes |
|------|-------|
| Mode | 0 LSB, 1 USB, 2 CW (received on the upper side), 3 CW-R (lower side), 4 AM, 5 FM (narrow) |
| AgcMode | 0 off (unity gain), 1 fast (2 ms attack / 100 ms decay), 2 medium (10 ms / 500 ms), 3 slow (50 ms / 2 s) |
| KeyerMode | 0 straight, 1 iambic A, 2 iambic B, 3 bug, 4 ultimatic |
| Band | 0 80 m (3.5–4.0 MHz), 1 40 m (7.0–7.3), 2 30 m (10.1–10.15), 3 20 m (14.0–14.35), 4 17 m (18.068–18.168), 5 15 m (21.0–21.45); `0xFF` in `State.band` = outside every band |
| TxState | 0 receiving, 1 switching to transmit, 2 transmitting, 3 switching to receive, 4 inhibited (SWR above 5:1) |

Default bandwidths: LSB/USB 2700 Hz, CW/CW-R 500 Hz, AM 6000 Hz, FM
12000 Hz. Digital modes (FT8, PSK31, ...) are run by a client through USB
or LSB on the `audio` and `tx_audio` channels; the payload contains no
digital-mode modem.

## 4. Commands (`app/sdr/set`)

Request: `[1][code][arguments]`. Reply: `[1][status]` and, with `Ok`, the
36-byte `State` after the change.

| code | name | arguments | range and effect |
|------|------|-----------|------------------|
| 1 | Frequency | `u32` Hz | 3 500 000–21 450 000. Dial frequency. `Refused` if transmitting and the new frequency is outside an amateur band |
| 2 | Mode | `u8` Mode | sets the bandwidth to the mode's default; leaving CW releases the key and discards pending CW text |
| 3 | Bandwidth | `u16` Hz | 50–12 000 |
| 4 | Agc | `u8` AgcMode | |
| 5 | AgcTiming | `u16` attack ms, `u16` decay ms, `u16` hang ms | attack and decay 1–10 000, hang 0–10 000; the reported AgcMode does not change |
| 6 | Volume | `u8` | 0–100 |
| 7 | Ptt | `u8` | 0 or 1. `Refused` outside an amateur band or while inhibited with PTT still held |
| 8 | Power | `u8` percent of 5 W | 0–100. While transmitting it applies from the next transmission |
| 9 | KeyerSpeed | `u8` WPM | 5–50 |
| 10 | KeyerMode | `u8` KeyerMode | |
| 11 | CwPitch | `u16` Hz | 300–1200 |
| 12 | Band | `u8` Band | tunes to the band's lower edge in its usual sideband (LSB on 80 m and 40 m, USB above) |
| 13 | Rit | `i16` Hz | −9999–9999; 0 turns RIT off |
| 14 | SpectrumRate | `u8` frames/s | 0–20; 0 stops the frames |
| 15 | Key | `u8` | 0 or 1: straight key up/down. CW modes only; keys the transmitter with semi break-in (300 ms hang) |
| 16 | CwText | 1–48 ASCII bytes | sent as Morse at the keyer speed. `Refused` outside CW, outside a band, or while text is still being sent |
| 17 | Synth | `u8` I2C bus, `u8` 7-bit address, `u32` crystal Hz | bus 0–1, address 0–0x7F, crystal 25 000 000 or 27 000 000; reprograms the Si5351. `Hardware` if it does not answer |

Examples (hex request bodies):

| request | meaning |
|---------|---------|
| `01 02 04` | mode AM |
| `01 01 d0 f0 6b 00` | frequency 7 074 000 Hz |
| `01 07 01` | PTT on |
| `01 0e 05` | five spectrum frames a second |
| `01 10 43 51` | send "CQ" in Morse |

## 5. Records

### State (36 bytes)

Reply of `app/sdr/state` and `app/sdr/set`; content of `app/sdr/status`.

| offset | type | field |
|--------|------|-------|
| 0 | `u8` | mode |
| 1 | `u8` | band code, or `0xFF` |
| 2 | `u8` | TxState |
| 3 | `u8` | AgcMode |
| 4 | `u32` | dial frequency, Hz |
| 8 | `u32` | local oscillator frequency as programmed, Hz (dial moved by RIT and, in CW receive, by the pitch) |
| 12 | `u16` | filter bandwidth, Hz |
| 14 | `u16` | CW pitch, Hz |
| 16 | `u8` | volume, 0–100 |
| 17 | `u8` | requested transmit power, percent |
| 18 | `u8` | power in effect, percent (reduced on high SWR) |
| 19 | `u8` | KeyerMode |
| 20 | `u8` | keyer speed, WPM |
| 21 | `u8` | spectrum frames per second, 0 = off |
| 22 | `u16` | flags (below) |
| 24 | `i16` | RIT offset, Hz, 0 = off |
| 26 | `u16` | CW text bytes still to send |
| 28 | `u32` | sample rate of the I/Q stream as last seen, Hz; 0 before the first batch |
| 32 | `u32` | sequence: counts accepted commands and state changes |

State flags:

| bit | name | set when |
|-----|------|----------|
| 0 | PTT | transmit is requested |
| 1 | KEY_DOWN | the CW key is down |
| 2 | SYNTH | the Si5351 answered and is programmed |
| 3 | IQ_LIVE | an I/Q batch arrived within the last second |
| 4 | SWR_TRIP | power was cut or the transmitter tripped on SWR since the last PTT |
| 5 | RIT | RIT is on |
| 6 | TX_AUDIO_LIVE | a transmit audio batch arrived within the last second |
| 7 | AUDIO_BOUND | the `audio` channel is bound |
| 8 | TX_IQ_BOUND | the `tx_iq` channel is bound |
| 9 | SPECTRUM_BOUND | the `spectrum` channel is bound |
| 10 | FRONT_END | the T/R, PA and key pins opened on this node |

Power-on state: 7 074 000 Hz, USB, 2700 Hz, AGC medium, volume 100,
power 50 %, keyer iambic B at 20 WPM, pitch 700 Hz, spectrum off.

### Meters (32 bytes)

Reply of `app/sdr/meters`; content of `app/sdr/meter`.

| offset | type | field |
|--------|------|-------|
| 0 | `u8` | S units, 0–9. Not calibrated to dBm: S9 is 26 dB below converter full scale, 6 dB per unit |
| 1 | `u8` | dB above S9 |
| 2 | `u8` | flags: bit 0 SWR_VALID (SWR and power fields were measured: transmitting, forward reading at least 64), bit 1 AUDIO_CLIP, bit 2 IQ_CLIP (each since the last report) |
| 3 | `u8` | reserved, 0 |
| 4 | `i16` | power in the passband, tenths of a dB relative to full scale |
| 6 | `i16` | AGC gain, tenths of a dB |
| 8 | `u16` | SWR × 100 (150 = 1.5:1; 9999 = open or short) |
| 10 | `u16` | forward power, raw 12-bit bridge reading |
| 12 | `u16` | reflected power, raw 12-bit bridge reading |
| 14 | `u16` | largest receive audio magnitude since the last report, 0–32767 |
| 16 | `u32` | I/Q batches processed |
| 20 | `u32` | I/Q samples lost (gaps in batch indices) |
| 24 | `u32` | audio batches published |
| 28 | `u32` | messages dropped: malformed batches received and publications the node refused |

Forward and reflected power are raw detector readings; there is no
calibration to watts (no hardware exists to calibrate against).

### Info (32 bytes)

Reply of `app/sdr/info`.

| offset | type | field |
|--------|------|-------|
| 0 | 3 × `u8` | payload version: major, minor, patch |
| 3 | `u8` | bins of a spectrum frame (64) |
| 4 | `u16` | modes offered, bit n for Mode code n (`0x3F`) |
| 6 | `u8` | longest CwText (48) |
| 7 | `u8` | highest command code understood (17) |
| 8 | `u32` | lowest dial frequency, Hz (3 500 000) |
| 12 | `u32` | highest dial frequency, Hz (21 450 000) |
| 16 | 16 bytes | ASCII name, zero padded (`sdr-transceiver`) |

## 6. CAT (`app/sdr/cat`)

The request body is Kenwood TS-480 CAT text, any number of commands each
ended by `;`. The reply is the concatenated responses; set commands
answer nothing, anything not understood or not possible answers `?;`. A
command may be split over two requests. Acted on: `FA` (read and set; frequency, 11 digits Hz), `FB` (read),
`MD` (1 LSB, 2 USB, 3 CW, 4 FM, 5 AM, 7 CW-R), `IF`, `ID` (answers
`ID019;`), `TX`, `RX` and `PC` (power, 3 digits). Every other command,
including those the `sdr-radio-core` `CatParser` parses but the payload
has no function for (`AG`, `NB`, `VX`, ...), answers `?;`.

Example: request `FA;MD;ID;` → reply `FA00007074000;MD2;ID019;`.

CAT acts on the same radio as the binary commands; a bridge from a USB
CDC port or a TCP socket to this key gives WSJT-X/hamlib control.

## 7. Streams

### Channels

Declared in the image (`mw.channels` section, via
`mw_payload::channels!`), all optional:

| channel | direction | kind | content |
|---------|-----------|------|---------|
| `iq` | in | samples, microphone kind, `i16`, 8000–48000 Hz | baseband I/Q from the sampling mixer: 2 channels, I then Q |
| `audio` | out | samples, `i16` | demodulated audio: 1 channel, at the I/Q rate |
| `tx_audio` | in | samples, `i16` | audio to transmit: 1 channel |
| `tx_iq` | out | samples, `i16` | exciter baseband: 2 channels, I then Q, at the transmit audio rate |
| `spectrum` | out | bytes | spectrum frames (below) |

A binding gives each channel a target on a node: a key, a key from one
other node, a driver point, or (inputs only) a local source:

```
mwctl bind sdr_payload.wasm iq=key:radio/iq audio=key:radio/audio \
    tx_audio=key:radio/tx_audio tx_iq=key:radio/tx_iq spectrum=key:radio/spectrum
mwctl bind sdr_payload.wasm iq=remote:0011223344556677:radio/iq audio=key:radio/audio
```

An unbound channel is simply not used: with only `iq` and `audio` bound
the payload is a receiver; with none bound it is a front-end controller
(synthesizer, T/R, keyer) for a DSP running elsewhere.

### Sample batches

`iq`, `audio`, `tx_audio` and `tx_iq` carry the middleware's sample batch
format (`middleware::stream::samples`, version 1): a 32-byte header and up
to 480 bytes of data in one message of at most 512 bytes.

| offset | type | field | value here |
|--------|------|-------|------------|
| 0 | `u8` | format version | 1 |
| 1 | `u8` | sensor kind | 1 (microphone) |
| 2 | `u8` | sample format | 0 (`i16`) |
| 3 | `u8` | channels | 2 for I/Q, 1 for audio |
| 4 | `u32` | sample rate, Hz | |
| 8 | `u64` | index of the first sample frame | counts frames since the stream started |
| 16 | `u64` | timestamp of the first frame, µs | |
| 24 | `u16` | frames in this batch | |
| 26 | `u16` | range | 0 |
| 28 | `u32` | scale | 0 |
| 32 | `i16` × frames × channels | samples, interleaved | full scale ±32767 |

Rules the payload follows and expects:

- I/Q: at most 120 pairs a message (480 bytes). Audio: at most 240
  samples a message.
- The sample rate is whatever the batches say, 8000–48000 Hz. The payload
  redesigns its filters when the rate of `iq` changes; settings survive.
- One `audio` batch is published for every `iq` batch, with the same
  frame count, rate and timestamp. The `audio` index counts audio frames
  published: lost input is not filled in.
- `tx_iq` is published only while transmitting, at the rate of
  `tx_audio`; a `tx_audio` batch of more than 120 samples becomes two
  `tx_iq` batches. While transmitting, `audio` carries silence.
- Sideband convention: a signal above the local oscillator has I leading
  Q (`I = cos`, `Q = sin` for a positive frequency).
- Delivery is publish/subscribe without acknowledgement or back pressure.
  A lost batch is seen as a gap in the index; the payload counts lost
  frames in `Meters.iq_lost` and carries on. A malformed batch is counted
  in `Meters.dropped`.

### Spectrum frames

One message of 80 bytes on `spectrum`, `SpectrumRate` times a second
while I/Q arrives:

| offset | type | field |
|--------|------|-------|
| 0 | `u8` | `API_VERSION` |
| 1 | `u8` | flags: bit 0 = transmitting (the frame shows the transmitted baseband) |
| 2 | `u8` | number of bins (64) |
| 3 | `u8` | reserved, 0 |
| 4 | `u32` | centre frequency, Hz (the local oscillator) |
| 8 | `u32` | span, Hz (the I/Q sample rate) |
| 12 | `u32` | frame counter |
| 16 | `u8` × bins | bin `k` covers `centre + (k − bins/2) × span / bins`; value `v` is `−127.5 + v/2` dB relative to full scale |

A waterfall is these frames stacked by the client.

### Throughput limits of the channel mechanism

Numbers from the middleware code at the pinned revision:

| limit | value | consequence |
|-------|-------|-------------|
| message size (`MAX_MESSAGE`) | 512 bytes | 120 I/Q pairs or 240 audio samples a message |
| 48 kHz I/Q | 400 messages/s, 204.8 kB/s in | plus 400 audio messages/s (272 bytes each) out |
| 8 kHz I/Q | 67 messages/s, 34 kB/s | |
| fuel per call (`FUEL_PER_CALL`) | 1 000 000 | one I/Q batch costs at most 124 478 fuel (AM), so a batch always fits a call |
| payload tick (`MIN_TICK_MS`) | 10 ms | control and keyer timing resolution without the 1 kHz timer |
| subscriptions (`MAX_SUBSCRIPTIONS`) | 8 | two are used (`iq`, `tx_audio`) |
| served keys (`MAX_SERVES`) | 8 | five are used |
| posix node outbox (`OUTBOX`) | 64 messages | a subscriber that stalls for 160 ms at 48 kHz loses batches |
| serial link frame (`MAX_RAW_FRAME`) | 1024 bytes, 5 overhead | a 115 200 baud link carries about 11 kB/s: not even 8 kHz I/Q; I/Q needs USB, Ethernet or in-node delivery |
| local microphone source | mono only; PCM at most 240 samples and at least 10 ms a message, so at most 16 kHz | cannot supply I/Q (two channels); see README "Middleware gaps" |
| local sinks | none: an output channel cannot bind to a local device | `audio` and `tx_iq` leave the node as keys or through a driver point |

## 8. Test generator (`sdr_iqgen.wasm`)

A second payload used by the simulator runs. It publishes I/Q on channel
`iq_out` (default key `radio/iq`) and a 1 kHz tone at 16 kHz on
`audio_out` (default key `radio/tx_audio`), and serves
`app/iqgen/signal`: request `[signal]` or `[signal][rate in kHz]`,
answered with the same two bytes.

| signal | I/Q |
|--------|-----|
| 0 | nothing |
| 1 | two tones: +1000 Hz and −1500 Hz, each −14 dBFS |
| 2 | AM: carrier at the centre, −10 dBFS, 50 % modulated with 700 Hz |
| 3 | CW: a carrier 700 Hz above the centre, −14 dBFS |
| 4 | signal 1 with every tenth batch left out |
