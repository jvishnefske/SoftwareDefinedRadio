# The middleware control tool. Middleware is folding mwctl into one `mw`
# binary: override with `just mw=mw deploy`.
mw := "mwctl"

wasm := "target/wasm32-unknown-unknown/release"
streams := "iq=key:radio/iq audio=key:radio/audio tx_audio=key:radio/tx_audio tx_iq=key:radio/tx_iq spectrum=key:radio/spectrum"

# Build the payload and the test generator to wasm32
build:
    cargo build --release --target wasm32-unknown-unknown -p sdr-payload -p sdr-iqgen

# Host tests of the library, the API, the payload and the tools
test:
    cargo test --workspace

# Run the payload in payload-sim (on PATH) and check every stream numerically
sim: build
    cargo build --release -p sdr-tools
    scripts/sim-check.sh

# Bind the channels to keys and start the payload on a node
deploy: build
    {{mw}} bind {{wasm}}/sdr_payload.wasm {{streams}}
    {{mw}} upload --start {{wasm}}/sdr_payload.wasm

# Fuzz every target for FUZZ_SECONDS each (default 60); needs nightly,
# cargo-fuzz and atheris (fuzz/README.md)
fuzz:
    #!/usr/bin/env bash
    set -euo pipefail
    secs="${FUZZ_SECONDS:-60}"
    (
        cd fuzz
        for t in $(cargo fuzz list); do
            args=(-max_total_time="$secs")
            if [ -f "$t.dict" ]; then args+=(-dict="$t.dict"); fi
            cargo fuzz run "$t" -- "${args[@]}"
        done
    )
    mkdir -p fuzz/artifacts/sexpr
    python3 fuzz/fuzz_sexpr.py fuzz/corpus/sexpr -dict=fuzz/sexpr.dict \
        -max_total_time="$secs" -artifact_prefix=fuzz/artifacts/sexpr/
