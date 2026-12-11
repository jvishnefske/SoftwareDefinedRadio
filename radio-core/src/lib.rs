//! Portable radio logic of the SDR transceiver.
//!
//! Everything a radio needs that is not a peripheral: the DSP chain,
//! modulation and demodulation for CW, LSB, USB, AM and FM, AGC, filters,
//! the keyer, VFO and Si5351 frequency planning, the radio state machine and
//! the TS-480 CAT parser. The crate is `no_std`, allocates nothing and
//! touches no hardware, so the same code runs in
//!
//! * the middleware payload (`payload/`, `wasm32-unknown-unknown`),
//! * the bare-metal STM32G474 firmware (`firmware/`), and
//! * host unit tests (`--features std`).
//!
//! # Features
//!
//! * `std` — float maths from `std` instead of `libm` (host tests).
//! * `defmt` — `defmt::Format` for the public types.
//!
//! # Design Principles
//!
//! - **Immutable-by-default**: State transitions return new instances
//! - **Type-driven design**: Custom types enforce invariants at compile time
//! - **Functional core, imperative shell**: Pure logic separated from I/O
//! - **Explicit error handling**: All fallible operations return `Result`

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

/// Float maths for `no_std` builds
pub mod math;

/// Digital Signal Processing
///
/// Filters, oscillators, modulation/demodulation algorithms.
pub mod dsp;

/// Radio Control Logic
///
/// State machines and business logic for radio operation.
pub mod radio;

/// Power Management
///
/// Battery monitoring, USB-PD, thermal management.
pub mod power;

/// Communication Protocols
///
/// CAT command parser, IQ data formatting.
pub mod protocol;

/// Shared types used across modules
pub mod types;

/// System configuration and constants
pub mod config;
