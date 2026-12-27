# Audio sources for the LS9 player

This page plans how [`ls9-player`](../ls9-player/README.md) grows from one
source (Sendspin) to several, starting with AirPlay 2. It fits the
[LS9 software plan](LS9_USERSPACE.md): first a temporary player beside
the stock software, later a replacement userland (own root filesystem,
newer kernel through kexec, see
[boot stages](HARDWARE.md#encryption-of-the-boot-stages-2026-12-23)).

## Where AirPlay 2 fits

| Stage | Stock AirPlay 2 (`airplay_v2`) | Our AirPlay 2 receiver |
|---|---|---|
| Temporary player (now) | Runs: official, listens on TCP 7000, advertised by the stock `mdnsd` | Optional second target with its own name, port and device ID. iPhones and Music Assistant then list two AirPlay targets for the speaker, as with Sendspin |
| Persistent player | Runs | Optional, off by default |
| Replacement userland | Gone, with Cast and Spotify Connect | The speaker's only AirPlay target, under the speaker's name |

The receiver matters most for the replacement userland. Building it now,
as an opt-in second target, lets us qualify it on the hardware while the
official one remains.

Compatibility targets: iPhone, iPad and Mac (AirPlay 2 buffered audio and
realtime audio), Music Assistant's AirPlay 2 sender, and AirPlay 2
grouping with other AirPlay 2 speakers.

## Library: shairplay

[shairplay](https://github.com/metaneutrons/shairplay-rust) (crate
`shairplay`, 0.13.0 on [docs.rs](https://docs.rs/shairplay/latest/shairplay/))
is a pure Rust AirPlay receiver (AirPlay 1 and 2), checked on 2026-12-27:

| Topic | Finding | For us |
|---|---|---|
| AirPlay 2 | HomeKit pairing (transient, PIN 3939, or persistent with a pluggable store), encrypted RTSP, PTP timing inside the library, buffered AAC (type 103, symphonia), realtime ALAC (type 96, own decoder) | Covers the protocol. Persist the pairing store and the hardware address in `/lsync`, or every restart looks like a new device |
| Features | `ap2` (implies `resample`), `fairplay` (default), `video`, `hls` | Build with `default-features = false, features = ["ap2"]` |
| License | LGPL-3.0-or-later. The `fairplay` code is a restructured port of GPL-3.0 `playfair`, by its author "not a clean-room implementation" | LGPL in our MIT binary is fine while its source stays published. Leave out `fairplay`: AirPlay 2 senders do not need it |
| Stack | tokio, `mdns-sd` on Linux (no Avahi), `#![forbid(unsafe_code)]`, Rust 1.94+ | Builds with our toolchain. tokio stays inside the AirPlay module on its own runtime thread |
| Audio interface | `AudioHandler::audio_init(AudioFormat)` returns an `AudioSession`; `audio_process(&[f32])` delivers interleaved f32 PCM, `audio_flush()` on seek. Volume in dB (`on_volume`), metadata, cover art, progress in 44.1 kHz RTP units | **No presentation time.** The library keeps PTP timing internal; we cannot place samples on the AirPlay timeline as the Sendspin playout does |
| Limits | Pre-1.0 (pin the minor version). Like every third-party AirPlay 2 receiver it cannot send play, pause or skip back to an iPhone; AirPlay 1 DACP works | The speaker's touch controls can pause locally, not the sender's queue |

The missing timestamps decide multi-room behaviour. Alone, a receiver can
play as samples arrive plus a fixed latency. In a group with other AirPlay
2 speakers, its output has to land on the PTP-scheduled time. Phase 0 below
measures how the library paces `audio_process`. If grouping drifts, the
options are an upstream API that passes the PTP presentation time with the
samples, a fork, or a different library. The module boundary keeps that
choice open.

## Modular player

`ls9-player` today is one crate: shared parts (Binder focus, ALSA,
speaker control, mDNS, supervisor) and the Sendspin module. More sources
should not mean more processes fighting over the output, and each source
should be optional at build time.

**Core services** (no source knowledge):

- **Output arbiter**: claim, release, takeover and hold. Backend now:
  Libre's focus service over Binder. Backend later: direct ALSA with an
  in-process arbiter, once the stock services are gone
- **Playout**: timestamped PCM to ALSA with drift correction (today's
  Sendspin playout), plus a plain paced path for sources without
  timestamps
- **Speaker**: volume, mute, play status, source changes and touch
  controls. Backend now: control port 50007 and LUCI 7777. Backend later:
  the controller's UART directly
- **State**: identity, pairing records and settings in `/lsync`
- **Discovery**: one mDNS responder for every service the process
  advertises

**Sources** implement one interface: start and stop, submit audio (with
or without presentation time), report state, receive volume and controls,
offer metadata. One process runs every enabled source. The arbiter
applies the speaker's rule: the newest source takes the output, the
previous one is paused (with the
[pause hold](../ls9-player/README.md#pause-hold-2026-12-27)) or stopped.

**Build features**: `sendspin` (default), `airplay2` (opt-in, pulls in
shairplay and tokio), later `spotify` (librespot) and `local` (WAV clips).
shairplay's `fairplay` feature stays off by default: AirPlay 2 audio does
not use it. It matters only for older AirPlay 1 senders that expect it and
for screen mirroring, and can be switched on as its own feature if wanted.
A build without `airplay2` stays small and std-only apart from today's
crypto crates.

**Step 1 (done, 2026-12-27).** `src/source.rs` defines `Source`, the
`Host` with the core services (output arbiter, PCM output, stop request,
log) and `run_sources`, which runs every enabled source on its own
thread. Sendspin runs as `SendspinSource` with unchanged options, state
paths and behaviour. The `sendspin` feature (default) gates its module,
the WebSocket code and the crypto crates; CI also builds, lints and tests
without it. The shared wall clock moved to `src/time.rs`.

**Step 2, with the second source.** Today each source still opens its
own connections to the speaker's control and event ports, which the
speaker allows. A shared speaker service (one connection, fanned out to
the sources) and a shared mDNS responder follow when AirPlay 2 lands. The
audio thread's playout stays Sendspin's; the paced path for sources
without timestamps is added next to it. Turn the crate into a Cargo
workspace only if the features stop being enough.

## Phases

1. **Evaluate on the desktop.** Build shairplay with `ap2` on macOS or
   Linux behind a thin test harness. Play from an iPhone and from Music
   Assistant's AirPlay 2 sender. Measure how `audio_process` is paced,
   the end-to-end latency, behaviour on seek, volume and reconnect, and
   drift in a group with another AirPlay 2 speaker.
2. **ARMv7 build.** Static musl build with `airplay2`: binary size,
   memory, threads, CPU while decoding AAC on the LS9.
3. **Opt-in second target on the speaker.** Own name and device ID, RTSP
   on a free port, pairing store and hardware address in `/lsync`, output
   through the arbiter, volume to the speaker's own scale. The stock
   AirPlay 2 stays untouched. While one AirPlay receiver streams the other
   cannot get the output, so the PTP ports only clash if both try at once.
4. **Timing.** Depending on phase 1: paced playout, or an upstream
   timestamped interface for grouping.
5. **Replacement userland.** The receiver takes the speaker's name and
   device ID once `airplay_v2` is gone.

## Open questions

- Does shairplay pace `audio_process` at playback time or as fast as it
  decodes, and which latency does it announce to senders?
- Does Music Assistant's AirPlay 2 sender pair with it without FairPlay,
  as AirPlay 2 senders normally do?
- Memory and CPU of tokio plus AAC decoding next to the stock services on
  the LS9.
- Does the stock `airplay_v2` hold the PTP ports only during a session?
  On the A100 it held TCP 7000 and no UDP 319/320 while idle
  (2026-12-27).
