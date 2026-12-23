#!/bin/sh
# Build a static armv7 (hard-float, musl) ssclient in an emulated Alpine container.
# Needs Docker with linux/arm/v7 emulation (Docker Desktop has it).
set -eu
cd "$(dirname "$0")"
docker run --rm --platform linux/arm/v7 -v "$PWD":/src -w /src alpine:3.25 sh -c '
  apk add --no-cache build-base linux-headers >/dev/null &&
  gcc -static -O2 -Wall -Wno-unused-function -Wno-unused-variable -Wno-unused-label \
      -Wno-sign-compare -Wno-pointer-to-int-cast -Wno-int-to-pointer-cast \
      -Iinclude -o ssclient ssclient.c binder.c pcm.c -lm'
ls -l ssclient
