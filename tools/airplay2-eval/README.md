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

It logs every callback (stream format, first PCM, flush, volume in dB,
progress, metadata, connects, errors) and once a second how the PCM is
paced: frames per second, call sizes and gaps, and how far the delivered
audio is ahead of or behind the wall clock. Volume is applied as a gain.
The hardware address is kept in `~/.config/airplay2-eval/hwaddr`, so
senders see the same device on every run. Logs contain the senders' IP
addresses; keep them out of the repository.
