# airplay2-eval

Phase 1 of [Audio sources for the LS9 player](../../docs/LS9_SOURCES.md):
runs the [shairplay](https://github.com/metaneutrons/shairplay-rust)
AirPlay 2 receiver (features `ap2` and `fairplay`) on a desktop and
measures what the LS9 player would get. Not part of `ls9-player`.

```sh
cargo run --release -- --name "AirPlay 2 Eval" --wav /tmp/ap2.wav
cargo run --release --features play -- --play          # also play on the default output
RUST_LOG=shairplay=debug cargo run --release -- …       # library detail
```

Options: `--name`, `--rate` (output rate, default 48000, the LS9's),
`--wav PATH`, `--pin PIN` (persistent HomeKit pairing instead of transient),
`--play` (needs the `play` feature).

The `timed` feature needs shairplay's unreleased timed-frame API and builds
against a local working copy:

```sh
cargo run --release --features play,timed \
  --config 'patch.crates-io.shairplay.path="/path/to/shairplay-rust"' \
  -- --timed --play --model RevoxA100 --txt manufacturer=Revox --no-txt osvers
```

`--timed` turns on timed delivery: it logs each frame's lead before its
anchored play time, lost packets, filled silence and drops once a second,
and with `--play` starts playout at the anchored time. `--model` sets the
advertised model (default `Speaker1,1`, a speaker icon instead of an Apple
TV), `--txt key=value` adds or replaces an `_airplay._tcp` TXT record and
`--no-txt key` removes one. The patch rewrites `Cargo.lock`; don't commit
that change.

It logs every callback (stream format, first PCM, flush, volume in dB,
progress, metadata, connects, errors) and once a second how the PCM is
paced: frames per second, call sizes and gaps, and how far the delivered
audio is ahead of or behind the wall clock. Volume is applied as a gain.
The hardware address is kept in `~/.config/airplay2-eval/hwaddr`, so
senders see the same device on every run. Logs contain the senders' IP
addresses; keep them out of the repository.
