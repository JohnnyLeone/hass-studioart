#!/bin/sh
# Build a static ARMv7 hard-float (musl) ls9-player for the LS9 and run the
# tests, selftest and probe on ARMv7 under emulation.
# Needs Docker with linux/arm/v7 emulation (Docker Desktop has it).
#
# A static musl binary avoids the LS9's glibc 2.27 and library set. Rust's
# standard library supports the LS9's Linux 3.8.13 kernel (minimum 3.2).
set -eu
cd "$(dirname "$0")"
docker run --rm --platform linux/arm/v7 -v "$PWD":/src -w /src \
  -e CARGO_TARGET_DIR=/src/target/armv7 \
  -e RUSTFLAGS="-C target-feature=+crt-static -C relocation-model=static" \
  alpine:3.22 sh -c '
    apk add --no-cache cargo file >/dev/null &&
    rustc --version &&
    cargo test --release --quiet &&
    cargo build --release --quiet &&
    bin=target/armv7/release/ls9-player &&
    file "$bin" &&
    ls -l "$bin" &&
    "$bin" selftest | tail -1 &&
    "$bin" probe'
cp target/armv7/release/ls9-player ls9-player-armv7
ls -l ls9-player-armv7
