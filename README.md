# SDR Transceiver

A software-defined radio transceiver for the amateur HF bands (80 m to
15 m; CW, LSB, USB, AM, narrow FM), built as a **payload for
[middleware](https://github.com/jvishnefske/middleware)**: a WebAssembly
image that the middleware base firmware (or its Linux node, or its
desktop simulator) loads and runs. The radio is controlled through
request/response keys and its sample streams travel over middleware
channels, so the same image is a whole radio, a DSP node fed with
recorded I/Q, or a front-end controller, depending on how a node binds
its channels.

The hardware design (USB-C powered, STM32G474, Si5351A, FST3253 sampling
mixer, 5 W PA) is in `sdr_kicad/`; its schematic is unfinished and no
board exists.

## Status

| part | state |
|------|-------|
| Radio library (`radio-core`) | complete, host tested |
| Control API (`api`, `docs/api.md`) | version 1 |
| Payload (`payload`) | builds to wasm32 (104 kB), passes middleware `abi-check`, verified in `payload-sim` |
| Real-time on a microcontroller | **not feasible as built: see below** |
| Bare-metal firmware (`firmware`) | kept as a thin shell on `radio-core`; builds, never run on hardware |
| Schematic | not finished |
| Anything on radio hardware | not exercised: no board exists |

## Feasibility: where this runs in real time

**An interpreted payload cannot run this DSP on a microcontroller.** The
numbers, measured, not estimated:

| quantity | value | source |
|----------|-------|--------|
| receive cost | about 900 fuel (Wasm operators) per I/Q sample: 43.3 M fuel/s at 48 kHz, 7.4 M fuel/s at 8 kHz | `payload-sim`, wasmi fuel metering, this payload |
| transmit cost | 16.2 M fuel/s (SSB exciter on 16 kHz audio, 48 kHz I/Q still arriving and muted) | same |
| interpreter speed on an MCU | about 1.4 M fuel/s (ESP32-S3 badge, radio active) | middleware `design.md`, "Interpreter speed on the badge": the only on-device figure in that repository |
| interpreter speed on a desktop | about 860 M fuel/s (i5-13600K, one core) | this payload: 20 s of 48 kHz I/Q in 1.0 s |

So on that microcontroller the receiver would need 31 times real time at
48 kHz and 5 times real time even at 8 kHz. A faster part (RP2350,
i.MX RT1050) would have to be 5 to 30 times faster than the measured one;
the middleware repository has no measurement for them, so this is not
claimed. On a Linux node (`mw-posix-node`) the payload runs 20 times
faster than real time on a desktop CPU, which leaves room for a
Raspberry-Pi-class machine (not measured).

What is realistic:

| host | control (API, synthesizer, T/R, keyer, SWR) | DSP at 8 kHz | DSP at 48 kHz |
|------|-------|-------|-------|
| MCU base firmware (wasmi) | yes: light (idle, 14 calls cost 51 k fuel in the simulator), 10 ms tick | no (5× too slow on the measured part) | no (31× too slow) |
| `mw-posix-node` on a PC | no peripherals (the node offers none) | yes | yes (20× headroom measured) |
| `payload-sim` on a PC | simulated peripherals | yes | yes |

What would make a one-board radio feasible: the DSP has to run native in
the base firmware, as a driver the payload only controls. Middleware ABI 9
already has the hook (a channel bound to a *driver point*); what is
missing is listed under "Middleware gaps". `radio-core` is `no_std` and
free of hardware access for exactly this reuse: the same `Receiver` and
`Transmitter` can be linked into a base firmware.

The working split today is two nodes: a microcontroller node runs this
payload with no stream bound (it controls the Si5351, T/R, PA, keyer and
SWR protection, and serves the API), and a Linux node runs the same image
with the streams bound and does the DSP. The I/Q still has to reach the
Linux node, which no base firmware can do yet (gap 1).

## Structure

```
radio-core/   sdr-radio-core: portable radio logic, no_std, no hardware access
              (DSP chains, modulation, AGC, filters, spectrum, keyer, VFO,
              Si5351 arithmetic, T/R sequencing, CAT parser, power policy)
api/          sdr-api: the wire schema of the control API, defined once
payload/      sdr-payload: the middleware payload (wasm32) on mw_payload
iqgen/        sdr-iqgen: test signal generator payload for the simulator
tools/        sdr-tools: binding records for payload-sim, stream analysis
firmware/     bare-metal STM32G474 shell (own workspace, thumbv7em)
sdr_frontend/ browser front end (own workspace; not part of this change)
docs/api.md   every key, request, reply and stream format
scripts/      sim-check.sh: the simulator verification run by CI
sdr_kicad/, custom_lib/, kicad_lib/   hardware design
```

The portable logic was moved, not rewritten: the 567 host tests that
covered it in `firmware/` moved with it and pass unchanged in behaviour.
`firmware/` re-exports `sdr_radio_core` under the old module paths.

## Control API

Served keys (request/response) and publications; full description in
[`docs/api.md`](docs/api.md).

| key | |
|-----|-|
| `app/sdr/info` | version, capabilities |
| `app/sdr/state` | mode, frequency, LO, bandwidth, AGC, volume, T/R state, power, keyer, flags |
| `app/sdr/meters` | S-meter, signal level, AGC gain, SWR, forward/reflected, stream counters |
| `app/sdr/set` | one command: frequency, mode, bandwidth, AGC mode and timing, volume, PTT, power, keyer speed and mode, CW pitch, band, RIT, spectrum rate, key, CW text, synthesizer location |
| `app/sdr/cat` | Kenwood TS-480 CAT text |
| `app/sdr/status` (published) | state, on change and every second |
| `app/sdr/meter` (published) | meters, 5 Hz |

Messages are fixed-layout little-endian records with a version byte,
not protobuf: a payload has no heap and `prost` needs `alloc`.

## Streams

| channel | direction | carries |
|---------|-----------|---------|
| `iq` | in | baseband I/Q, `i16`, 2 channels, 8–48 kHz, 120 pairs a message |
| `audio` | out | demodulated audio, `i16`, mono, at the I/Q rate |
| `tx_audio` | in | audio to transmit, `i16`, mono |
| `tx_iq` | out | exciter baseband I/Q, `i16`, 2 channels |
| `spectrum` | out | 64-bin spectrum frames, 0–20 a second |

All are optional and bound per node:

```
mwctl bind sdr_payload.wasm iq=key:radio/iq audio=key:radio/audio \
    tx_audio=key:radio/tx_audio tx_iq=key:radio/tx_iq spectrum=key:radio/spectrum
mwctl upload --start sdr_payload.wasm
```

Limits of the channel mechanism (512-byte messages, 400 messages a second
at 48 kHz, no back pressure, loss counted by index gaps) are in
`docs/api.md`, section 7.

## Hardware access

Through the SDK's peripherals, behind the `Hardware` trait
(`payload/src/hardware.rs`; `payload/src/board.rs` implements it):

| function | SDK peripheral |
|----------|----------------|
| Si5351 quadrature LO | `i2c` |
| T/R relay, PA enable, CW key, five low-pass filter selects | `gpio` outputs |
| PA drive level | `pwm` duty |
| SWR bridge, forward and reflected | `adc::read` |
| paddles | `gpio` inputs with edge interrupts |
| keyer clock | `timer`, 1 kHz while keying |

Every peripheral is optional: a node without it reports so in the state
flags and the rest keeps working. The pin numbers in `Pins::DEFAULT` are
placeholders, because no middleware board definition for this radio
exists.

## Middleware gaps

Nothing in the middleware repository was changed. To run this radio on
one board it would need:

1. **A two-channel sample source at I/Q rates.** The only local sample
   source is the microphone route: mono, PCM at most 240 samples and at
   least 10 ms a message, so at most 16 kHz. I/Q needs an ADC-pair source
   (`SensorKind` for I/Q, 2 channels, 8–48 kHz, messages shorter than
   10 ms or larger than 512 bytes).
2. **A local sample sink.** An output channel cannot bind to a local
   device; `audio` (DAC or codec) and `tx_iq` (DAC pair or PWM) can only
   leave as keys or through a driver point.
3. **A native DSP driver.** Given the interpreter speed, the practical
   form of 1 and 2 is one driver point in the base firmware that runs
   `radio-core`'s `Receiver`/`Transmitter` between ADC and DAC and takes
   its settings from the payload.
4. **A base firmware for a suitable part.** `firmware-stm32` supports the
   STM32G0B1 only (Cortex-M0+, no FPU) and has no payload runtime; none
   of the base firmwares has the STM32G474 or a board definition with
   this radio's pins.
5. **Peripherals on the Linux node.** `mw-posix-node` answers
   `Unsupported` for GPIO, ADC, I2C, PWM and routes, so it can run the
   DSP but not the front end.
6. **The sample batch kind.** Streams are declared as `mic` samples
   because the batch format has only IMU and microphone kinds.

## Building and testing

Rust 1.100.1 with the `wasm32-unknown-unknown` target; `just` for the
recipes. On NixOS a host linker is needed: `nix shell nixpkgs#gcc -c ...`.

```
just build    # sdr_payload.wasm and sdr_iqgen.wasm
just test     # host tests: radio-core, api, payload, iqgen, tools
just sim      # run in payload-sim and check each stream numerically
just deploy   # mwctl bind ... ; mwctl upload --start ...   (just mw=mw deploy)
```

`just sim` needs `payload-sim` on `PATH`, built from a middleware
checkout at the revision pinned in `Cargo.toml`
(`cargo build --release -p payload-sim`). It feeds synthetic I/Q through
the bound `iq` channel, sets the mode through `app/sdr/set`, and requires
the expected tone on `audio` (or `tx_iq`) with at least 40 dB SNR and no
lost batch. Measured: USB 57 dB, LSB 48 dB, AM 48 dB, CW 47 dB, USB at
8 kHz 69 dB, SSB transmit 49 dB.

The bare-metal shell: `cargo build --manifest-path firmware/Cargo.toml
--release --target thumbv7em-none-eabihf`.

## The bare-metal firmware

Kept, deliberately: it is the only code for the STM32G474's own
peripherals (HAL wrappers, display, encoder, USB CDC) and the starting
point for the native DSP driver of gap 3. It now holds no radio logic of
its own; that is `radio-core`. It builds in CI and has never run on
hardware.

## License

MIT OR Apache-2.0 for the Rust crates. Hardware design: TBD.
