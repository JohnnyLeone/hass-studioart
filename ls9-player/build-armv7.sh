#!/bin/sh
# Build a static ARMv7 hard-float (musl) ls9-player for the LS9 and run the
# lints, tests, selftest and probe on ARMv7 under emulation. `tone` must fail
# cleanly there, as the container has no /dev/binder.
# Needs Docker with linux/arm/v7 emulation (Docker Desktop has it).
# An optional argument adds features, e.g. `./build-armv7.sh airplay2`.
#
# A static musl binary avoids the LS9's glibc 2.27 and library set. Rust's
# standard library supports the LS9's Linux 3.8.13 kernel (minimum 3.2).
# The explicit --target keeps the static flags off build scripts and proc
# macros, which must stay dynamic.
set -eu
cd "$(dirname "$0")"
features="${1:+--features $1}"
docker run --rm --platform linux/arm/v7 -v "$PWD":/src -w /src \
  -e FEATURES="$features" \
  -e CARGO_TARGET_DIR=/src/target/armv7 \
  -e RUSTFLAGS="-C target-feature=+crt-static -C relocation-model=static" \
  alpine:3.25 sh -c '
    apk add --no-cache cargo rust-clippy file >/dev/null &&
    rustc --version &&
    target=armv7-alpine-linux-musleabihf &&
    cargo clippy --release --quiet --target $target --all-targets $FEATURES -- -D warnings &&
    cargo test --release --quiet --target $target $FEATURES &&
    cargo build --release --quiet --target $target $FEATURES &&
    bin=target/armv7/$target/release/ls9-player &&
    file "$bin" &&
    ls -l "$bin" &&
    "$bin" selftest | tail -1 &&
    "$bin" probe &&
    { "$bin" tone; test $? -eq 3; } &&
    { "$bin" supervise tone; test $? -eq 3; } &&
    "$bin" test-clip /tmp/check.wav &&
    { "$bin" play /tmp/check.wav; test $? -eq 3; }'
cp target/armv7/armv7-alpine-linux-musleabihf/release/ls9-player ls9-player-armv7
ls -l ls9-player-armv7
