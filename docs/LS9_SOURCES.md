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
| Features | `ap2` (implies `resample`), `fairplay` (default), `video`, `hls` | Build with `ap2` and `fairplay`: iPhones need the FairPlay handshake (phase 1 results) |
| License | LGPL-3.0-or-later. The `fairplay` code is a restructured port of GPL-3.0 `playfair`, by its author "not a clean-room implementation" | LGPL in our MIT binary is fine while its source stays published. `fairplay` is accepted for this project: iPhones need it |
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
It includes shairplay's `fairplay` feature: AirPlay 2 audio keys come from
pairing, but iPhones refuse to stream without the FairPlay handshake
(phase 1 results).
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

## Phase 1 results (2026-12-27)

A desktop harness, `tools/airplay2-eval`, ran shairplay 0.13.0 as
a receiver on a Mac (removed once the work moved to the speaker; it is in
the history up to PR #62) (48 kHz output, fixed hardware address, transient
pairing) and logs every callback plus, once a second, how the PCM is
paced against the wall clock. It can play the audio and write a WAV file.

| Sender | Result |
|---|---|
| Music Assistant (AirPlay 2) | Paired, played realtime ALAC (type 96), **audibly stuttering**. Median 47,959 frames/s; single seconds from 823 to 58,830 |
| iPhone, without `fairplay` | **No playback.** After pairing iOS sends `POST /fp-setup`; the build without FairPlay cannot answer and iOS reports an error and retries |
| iPhone, with `fairplay` | Plays realtime ALAC (type 96, 44.1 kHz resampled to 48 kHz) plus the remote-control channel (type 130). Seek works. Median 47,885 frames/s, single seconds down to 1,294, 1.57 s behind real time after about two minutes |
| Volume | Arrives in dB for every step (`on_volume`), from both senders, every 100–200 ms while sliding. The application applies it: with the harness applying it as a gain, iPhone volume worked audibly while the stream still stuttered |

Findings for the player:

- **FairPlay is required for iPhones.** The audio keys come from pairing,
  but iOS runs the FairPlay handshake first. The `airplay2` feature
  therefore includes shairplay's `fairplay` feature (licence accepted for
  this project).
- **Realtime audio (type 96) needs a jitter buffer.** shairplay passes
  each UDP packet on as it arrives ("realtime = no playout buffer"): no
  reordering, no retransmission requests, no timing. Over Wi-Fi lost and
  late packets become gaps, and the stream falls behind. Both senders used
  type 96 in these runs.
- **Buffered audio (type 103) ignores the sender's timeline.** Its
  delivery thread anchors the earliest buffered frame 100 ms from local now
  and discards the PTP anchor time from `SETRATEANCHORTI`. Fine for one
  speaker, not for a group. Not exercised in these runs.
- **Pairing, setup, metadata, volume and seek work.** The protocol side
  is usable as it is.

Next: keep shairplay for the protocol and take the audio before it is
handed on, with its RTP timestamps, into our own playout (jitter buffer,
retransmission requests, PTP-anchored scheduling). That needs an API in
shairplay that delivers decoded frames with their RTP time and the
anchor (an upstream contribution), or a fork. The player's Sendspin
playout already schedules timestamped frames and corrects drift.

## Timed delivery design (2026-12-27)

What shairplay 0.13.0 has and lacks for playback on the sender's timeline,
from its source:

| Part | State |
|---|---|
| PTP | `spawn_ptp_sink` binds 319/320 only so iOS connects quickly, and logs the packets. `PtpClock` (local → master offset), `OffsetSmoother` and `PtpAnchor` exist in `net/ptp.rs` but nothing uses them: the sender's clock is not followed |
| Buffered audio (type 103) | Decoded frames wait in a `BTreeMap` keyed by RTP timestamp. `SETRATEANCHORTI` brings `anchor_rtp` and `anchor_time_ns` (PTP master time); the anchor time is discarded and delivery is paced from local now |
| Realtime audio (type 96) | One UDP data socket; each packet is decrypted, decoded and delivered at once. No RTP sequence or timestamp is passed on, and no control port is opened, so lost packets cannot be requested again |

The change, in steps that each stand alone:

1. **Follow the sender's PTP clock.** Match each Sync's local receive time
   with its Follow_Up's precise origin timestamp (same sequence ID), smooth
   the offset with the existing `OffsetSmoother`, keep it in a shared
   `PtpClock` and expose that clock. Without a delay request, as `nqptp`
   does for shairport-sync: the path delay is a constant offset, the same
   for every receiver of the group.
2. **Timed frames (opt-in).** A builder option turns on a provided
   `AudioSession` method that receives each decoded frame with its RTP
   timestamp and, once anchored, its PTP master playout time
   (`anchor_time_ns + (rtp - anchor_rtp) / rate`). Frames arrive as soon as
   they are decoded; the application schedules them. The default path,
   `audio_process` paced by the library, stays as it is.
3. **Realtime robustness.** Pass the RTP sequence number with each realtime
   frame, open the control port, request retransmission of missing
   sequence numbers, and keep a short reorder window.

The player then treats PTP master time like Sendspin's server time: the
`PtpClock` offset maps it to local time, and the existing playout buffers,
schedules and corrects drift.

**Step 1 status (2026-12-27).** Implemented in a local working copy of
shairplay: `PtpFollower` pairs Sync and Follow_Up by sequence ID, feeds the
existing `OffsetSmoother` and a shared `PtpClock`, which the server exposes
as `RaopServer::ptp_clock()` with `local_time_for(master_ns)`. Three unit
tests cover a matched pair, a mismatched sequence and a change of master;
the library's 171 tests pass. Live with an iPhone, the receiver locked onto
the iPhone's master clock before the stream started; the resulting master
time corresponds to the iPhone's uptime, as iOS counts PTP time from boot.
The clock is the host's wall clock (`SystemTime`), so an NTP step would
shift it; a monotonic base is a later refinement.

**Step 2 status (2026-12-27).** Implemented in the same working copy,
behind `RaopServerBuilder::timed_delivery(true)`. `AudioSession` gains three
provided methods whose defaults keep the old behaviour: `audio_frame`
(samples, RTP timestamp, sequence number), `audio_anchor` (RTP timestamp ↔
PTP master time, or `None` while paused or after a flush) and
`audio_flush_range`. Buffered streams hand frames over as decoded and pass
`SETRATEANCHORTI` and `FLUSHBUFFERED` through. Realtime streams keep the
control port open; the sender's sync packets give the anchor and FLUSH
reaches the session.

The realtime sync packet (`0x80 0xD7`), checked live against an iPhone:

| Bytes | Content |
|---|---|
| 4..8 | RTP timestamp that plays at the master time below |
| 8..16 | PTP master time, nanoseconds |
| 16..20 | RTP timestamp being sent at that moment |
| 20..28 | Master clock ID |

The two timestamps are always 77175 frames apart: the iPhone schedules
realtime audio 1.75 s ahead. The master time matched the followed
`PtpClock`'s "now" within a few milliseconds, and every frame arrived 1.5 to
1.8 s before its play time. The eval harness (`timed` feature) starts
playout at the anchored time and places frames by RTP position; with that,
the audio was clear.

**Step 3 status (2026-12-27).** The remaining stutter was packet loss:
about 20 % of the iPhone's realtime packets never reached the Mac, while
its socket dropped none and decryption and decoding never failed. The Mac's
peer-to-peer Wi-Fi (AWDL) was active, which is known to cause such loss.
Timed realtime streams now request missing sequence numbers on the
control port (`0x80 0xD5`, first and count; once more after 200 ms), take
the resent packets (`0x80 0xD6` plus the original packet), and hold a
gap for at most 500 ms in a reorder buffer before skipping it. With that the
iPhone stream played without dropouts. The library logs received, lost,
recovered and skipped packets every ten seconds.

**Music Assistant (2026-12-27).** Music Assistant's sender chose buffered
streaming (type 103) with ALAC this time. shairplay's buffered path knew only
AAC and picked the decoder from the packet's SSRC, which Music Assistant
sets to `0x12000000`, none of Apple's markers: nothing was decoded, without
an error. The working copy now takes the codec from a known SSRC marker,
else from the SETUP `audioFormat`, and decodes ALAC there too. With that it
played clean. Music Assistant runs its own PTP master on Unix time (5 ms
from the Mac's clock), which shairplay follows; it sends at real-time pace
about 1.37 s ahead, and frames reach the session 1.01 s before their play
time. Its first anchor lies about 340 ms in the past, so the first frames
arrive late; a player that has to stay in sync drops them instead of
starting late.

### Device icon (2026-12-27)

shairplay advertised the model `AppleTV2,1`, so iOS showed an Apple TV. A
non-Apple model (new builder option `model`) gives the plain speaker icon.
The stock STUDIOART receiver shows a hi-fi speaker instead. Its TXT record
has `model=RevoxA100`, `manufacturer=Revox`, a serial number and no Apple
OS fields, but those do not decide the icon (tested with the new
`txt_record` and `without_txt_record` options): the MFi authentication
feature bit (26) does. With it set, iOS shows the hi-fi icon, then sends
`/auth-setup` for the MFi challenge and gives up when it is not answered.
The stock `airplay_v2` opens `/dev/i2c-0` and carries the MFi strings
(`MFiSAP-ECDH`, `MFiAuthToken`): the A100's network module has Apple's
authentication coprocessor. This experiment established that advertising
MFi changes the icon and that iOS expects a working authentication endpoint.
It did not demonstrate a successful exchange.

Upstream contributions to shairplay are made under its contribution
licence (CLA). The work starts in a local working copy; whether it goes
upstream is a separate decision.

## On the speaker (2026-12-28)

shairplay is vendored and trimmed in
[`ls9-player/shairplay`](../ls9-player/shairplay/NOTICE.md) (Linux and
AirPlay 2 audio only, no own mDNS) and runs as the opt-in `airplay2`
source ([README](../ls9-player/README.md#airplay-2)): its own name and
device ID next to the stock receiver, port 7100, records published by the
player's responder, frames timed by the sender's anchor through the shared
playout, the speaker's volume, wake and output claim.

Results with an iPhone and Music Assistant:

- **Sound.** The first build distorted: the resampler's chunks vary in
  length (276–418 frames for 352 source frames), so timing each by its RTP
  timestamp overlapped or left holes at every packet (about 25 % silence).
  Limiting timestamp adjustments to 20 µs per chunk reduced the distortion
  but still left single-frame gaps. See the [timing tests](#playback-timing).
- **Stream end.** shairplay's TEARDOWN stopped buffered streams only; a
  realtime stream now ends on TEARDOWN or when its connection closes, and
  the output is released.
- **Speaker controls and volume.** The sender's `DACP-ID` and
  `Active-Remote` come with SETUP; the player finds its control server
  (`iTunes_Ctrl_<id>._dacp._tcp`) with an mDNS SRV query and sends the
  speaker's pause, play, next and previous, and its volume as
  `dmcp.device-volume`. Pause, resume and volume work both ways with the
  iPhone and with Music Assistant.
- **CPU.** On the LS9 (Linux 3.8, static 32-bit musl) the standard
  library's timed waits return at once and spin: one 300 ms
  `recv_timeout` used 60 ms of CPU. The idle loops of Sendspin and AirPlay
  used a third to half a core each. A sleep-based wait uses none; idle CPU
  went from about 85 % to about 0 %.
- **Size.** The binary with Sendspin and AirPlay 2 is 1.9 MB (Sendspin
  alone about 0.6 MB).

### MFi on the A100 (2026-12-28)

The [AirPlay receiver](../ls9-player/README.md#mfi-authentication) uses
the speaker's own authentication coprocessor. The player owns the I²C
bus handle and shairplay owns RTSP. At startup the player checks the
protocol major version (2 or 3) and reads the certificate once. A failed
probe leaves the MFi feature clear. The receiver reports its capabilities
in both mDNS services, `GET /info` and event-channel updates.

The player serializes signing requests and retries temporary bus errors
every 5 ms for up to two seconds per transfer. A short transfer fails
immediately because the device may have advanced its internal pointer.
The driver bounds certificate reads to 4,096 bytes and signatures to 512
bytes. These are local limits. Signing yields the Tokio worker so clock
and other network tasks can continue.

| Result of `POST /auth-setup` | RTSP status |
|---|---|
| No signer configured | 404 |
| Invalid sender request | 400 |
| Signer fails or supplies an empty response | 503 |
| Response prepared | 200 with a binary body |

The tests exercise the RTSP dispatcher with a simulated signer, including
the build without the optional FairPlay feature. On the A100 the player
found protocol 2.0 and a 908-byte certificate. It prepared the response in
275 ms. The iPhone showed the hi-fi icon, streamed for about 73 seconds
and disconnected cleanly. The output was 48 kHz stereo. This first build
did not log the input codec.

### Playback timing

The listener reported possible noise on tracks marked as lossy. During
60 seconds of steady playback the buffer stayed above 1.6 s at each
sample, with no late chunks or underruns. Nevertheless the player inserted
3,589 silent frames and dropped 11,570 frames. These are counter changes
after the initial silence while waiting for the scheduled start.

Synthetic PCM reproduced both timing errors. A start-time sweep also
exposed a rounding error near the halfway point between two samples.

| Test | Before | After |
|---|---|---|
| 480 blocks at Unix timestamps, 1,024 frames each | 1,839 drops, 6 silent frames | 0 drops, 0 silent frames |
| 352-frame packets at 44.1 kHz, variable resampler batches, 460 output blocks | 630 silent frames | 0 silent frames |
| Increasing sample values, 125 different start offsets | 7 offsets with discontinuities after the first two fixes | 0 after aligning to the first sample |

At current Unix timestamps the floating-point cursor advanced by 20.75 µs
per frame instead of 20.833… µs. Shared playout now accumulates the small
offset separately and aligns each block to the centre of its first audio
sample. AirPlay schedules packet boundaries from the total
output frame count. It tolerates 4 ms of resampler variation, corrects
larger errors by one frame inside a packet and restarts timing on jumps
over 20 ms. A pause or flush also resets the timeline.

The listener heard clean audio on both tracks with the updated build.
The iPhone connected twice, with a 275 ms MFi response each time. Both
connections used realtime stereo ALAC at 44.1 kHz, converted to 48 kHz.
The track labels do not establish which codec the phone sends. The
original session's input format remains unknown.

| Playout counter, seconds 10–70 after output claim | First build | Updated build |
|---|---:|---:|
| Inserted silent frames | 3,589 | 0 |
| Dropped frames | 11,570 | 4 |
| Repeated frames | 0 | 5 |
| Late chunks / underruns | 0 / 0 | 0 / 0 |

These are changes in the shared playout counters. They exclude the
AirPlay session's in-packet drift corrections. On reconnect the player
also inserted no further silence between seconds 10 and 30. Both sessions
released the output on disconnect. The previous receiver and volume were
restored after the trial.

## Open questions

- On the first updated connection a pause left only 15 ms of lead on
  resume. The output was claimed 444 ms after the first resumed frames
  arrived. Check for missed audio at startup with a known onset. The
  steady playback counters above cannot show whether it was clipped.
- Does shairplay pace `audio_process` at playback time or as fast as it
  decodes, and which latency does it announce to senders?
- Does Music Assistant's AirPlay 2 sender pair with it without FairPlay,
  as AirPlay 2 senders normally do?
- Memory and CPU of tokio plus AAC decoding next to the stock services on
  the LS9.
- Does the stock `airplay_v2` hold the PTP ports only during a session?
  On the A100 it held TCP 7000 and no UDP 319/320 while idle
  (2026-12-27).
