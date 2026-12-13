# Fuzzing

libFuzzer targets for every parser that reads CAT text, control API messages, simulator
output or KiCad files: four Rust targets (via
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz)) and one Python target (via
[atheris](https://github.com/google/atheris)).

| Target | Entry point | Oracles |
| --- | --- | --- |
| `cat_parser` | `sdr_radio_core::protocol::CatParser::feed` | no panic; a set command written back by `CatResponse` parses to the same command |
| `api_codec` | `sdr_api` `Command::decode`, `State`/`Meters`/`Info`/`SpectrumHeader::decode`, `decode_reply`, `decode_publication` | no panic; whatever decodes re-encodes to the bytes it was read from |
| `simlog_parse` | `sdr_tools::simlog::parse` | no panic; a parsed line, printed as `payload-sim` prints it, parses back to the same message |
| `payload_requests` | `sdr_payload::radio::Radio::request` on all five served keys, with clock ticks | no panic; replies decode; an `Ok` reply to `set` carries the radio's state |
| `fuzz_sexpr.py` | `kicad_lib.parser.sexpr.parse_sexpr` / `parse_sexpr_file` | `Ok` or `Err`, never an exception; parse -> `write_sexpr` -> parse is the identity |

`fuzz/` is its own Cargo workspace on nightly (`fuzz/rust-toolchain.toml`); the radio
workspace, its pinned toolchain and its coverage floor are not affected.

## Run locally

```bash
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
python3 -m pip install atheris
just fuzz                                  # every target, FUZZ_SECONDS (default 60) each
cd fuzz && cargo fuzz run cat_parser -- -max_total_time=60 -dict=cat_parser.dict
python3 fuzz/fuzz_sexpr.py fuzz/corpus/sexpr -dict=fuzz/sexpr.dict -max_total_time=60
```

A Rust crash is written to `fuzz/artifacts/<target>/`; reproduce it with
`cargo fuzz run <target> fuzz/artifacts/<target>/<file>`, fix the library code, and add the
input as a unit test next to the code it broke. A Python crash input is replayed with
`python3 fuzz/fuzz_sexpr.py <file>`; its regression tests are in `kicad_lib/tests/`
(`python3 -m unittest kicad_lib.tests.test_sexpr`).

## Corpus and dictionaries

`corpus/<target>/seed-*` are checked-in seeds: a CAT session, one request per command code
and one of each record, a few `payload-sim` lines, and two symbol libraries from
`custom_lib/`. Everything else the fuzzer adds is ignored by git. `<target>.dict` files hold
grammar tokens for the text formats.

## CI

`.github/workflows/fuzz.yml` runs every target for 60 s on pull requests and pushes, for
10 minutes daily (Rust corpora are then minimized), and on demand (`workflow_dispatch`,
seconds per target as input). Corpora are kept in the Actions cache so scheduled runs
build on each other; crashes are uploaded as `fuzz-artifacts-<target>`.
