#!/usr/bin/env bash
# Runs the payload in the middleware simulator against the test generator
# and checks the streams numerically: for each mode, synthetic I/Q goes in
# through the bound `iq` channel, the mode is set through the control API
# and the demodulated tone must come out of the `audio` channel.
#
# Needs `payload-sim` (from a middleware checkout at the revision pinned in
# Cargo.toml) on PATH, and `just build` plus `cargo build --release -p
# sdr-tools` done.
set -euo pipefail

cd "$(dirname "$0")/.."
wasm=target/wasm32-unknown-unknown/release
tools=target/release/sdr-tools
mkdir -p build

"$tools" bind "$wasm/sdr_payload.wasm" build/sdr.bind \
    iq=key:radio/iq audio=key:radio/audio tx_audio=key:radio/tx_audio \
    tx_iq=key:radio/tx_iq spectrum=key:radio/spectrum

# run <name> <stdin commands> [until-ms]
run() {
    printf '%b' "$2" | payload-sim "$wasm/sdr_payload.wasm" \
        --peer "$wasm/sdr_iqgen.wasm" --bind build/sdr.bind \
        --virtual --ticks 1000000 --until-ms "${3:-2000}" >"build/$1.log" 2>&1
    grep 'sdr_payload: fuel' "build/$1.log"
}

# check <name> <key> <expected Hz> <min SNR dB> [from-ms]
check() {
    echo "== $1"
    "$tools" analyze --key "$2" --from-ms "${5:-1000}" --expect-hz "$3" \
        --min-snr-db "$4" --max-lost 0 --min-batches 100 <"build/$1.log"
}

# Generator signals: 1 = tones at +1000 and -1500 Hz, 2 = AM with 700 Hz,
# 3 = carrier at +700 Hz. Set commands: 01 02 <mode>.
run usb '!req app/iqgen/signal 01\n'
check usb radio/audio 1000 40
run lsb '!req app/iqgen/signal 01\n!req app/sdr/set 010200\n'
check lsb radio/audio 1500 40
run am '!req app/iqgen/signal 02\n!req app/sdr/set 010204\n'
check am radio/audio 700 40
run cw '!req app/iqgen/signal 03\n!req app/sdr/set 010202\n'
check cw radio/audio 700 40
# 8 kHz I/Q: the rate is the stream's.
run usb8k '!req app/iqgen/signal 0108\n' 4000
check usb8k radio/audio 1000 40 2000
# Transmit: PTT through the API, the generator's 1 kHz audio in, upper
# sideband I/Q out; the bridge reads forward 2000, reflected 100.
run tx '!adc 0 2000\n!adc 1 100\n!req app/iqgen/signal 01\n!req app/sdr/set 010701\n'
check tx radio/tx_iq 1000 40
echo "== control API replies and spectrum"
run api '!req app/sdr/info\n!req app/sdr/state\n!req app/sdr/set 010204\n!req app/sdr/cat 46413b4d443b\n!req app/sdr/meters\n!req app/iqgen/signal 03\n!req app/sdr/set 010e05\n' 1000
"$tools" decode --spectrum-key radio/spectrum <build/api.log >build/api.txt
grep -m1 'reply app/sdr/info sdr-transceiver' build/api.txt
grep -m1 'reply app/sdr/set mode Am' build/api.txt
grep -m1 'reply app/sdr/cat cat "FA00007074000;MD5;"' build/api.txt
grep 'publish radio/spectrum' build/api.txt | tail -1
test "$(grep -c 'publish radio/spectrum' build/api.txt)" -ge 3
echo "sim-check: all streams and replies as expected"
