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

`ls9-player` shares Binder focus, ALSA, speaker control, mDNS and the
supervisor between the optional Sendspin and AirPlay 2 modules.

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
offer metadata. On the A100 each receiver runs under its own supervisor.
The [local handoff](#switching-between-airplay-and-sendspin) lets a new
stream take the output even during the other receiver's
[pause hold](../ls9-player/README.md#pause-hold-2026-12-27).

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

The realtime sync packet (`0x80 0xD7`), determined empirically from live
iPhone and Music Assistant streams (not from Apple documentation). Whether
bytes 4..8 carry a fixed offset relative to the audible frame is settled
only by the pending lip-sync comparison with the stock receiver:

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

**Firmware evidence** (stock `airplay_v2_0_4`, Thumb code):
`open("/dev/i2c-0")` and `ioctl(I2C_SLAVE, 0x10)` at `0x2df9e–0x2dfb0`;
certificate length and data from registers 0x30 and 0x31 at `0x2dede` and
`0x2df16`; the version helper at `0x2e0f8` reads register 0x02; version 3
writes a SHA-256 digest to 0x21 (`0x2dffa`, `0x2e01c`), any other version
a SHA-1 digest with a 2-byte length to 0x20 (`0x2e00c–0x2e04c`); signing
starts with 1 at 0x10 (`0x2e058–0x2e06a`), the signature comes from 0x11
and 0x12 (`0x2e07a`, `0x2e0b0`); transfers retry with `usleep(5000)`.
The `/auth-setup` handler (`0x362c2–0x3644c`) checks version byte 1 and 33
bytes, rejects an all-zero shared secret, derives key and IV with
`SHA1("AES-KEY"|"AES-IV" ‖ secret)`, signs receiver key ‖ sender key and
replies key, certificate and signature with big-endian lengths. The cipher
helpers (`0x2d9fc`, `0x2da22`) are unlabelled: AES-128-CTR and the 16-byte
truncation are confirmed by the iPhone accepting the response, not traced.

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

### Mac browser playback (2026-12-28)

The Mac used the A100 as its system audio output. Speech sounded ahead
of the picture and pausing sometimes returned audio to the Mac. The
following observations are from the build in PR #65.

| Measurement | Result |
|---|---|
| Core Audio stream latency | 88,200 frames at 44.1 kHz (2,000 ms) |
| Realtime ALAC sync packets | 17 of 17 requested 77,175 frames (1,750 ms) of lead, one master |
| RTP progression vs. master time between consecutive sync packets | −0.019 to +0.015 ms |
| Decoded audio queue | About 1.65 s during steady playback |
| ALSA queue in one sample | 4,096 frames at 48 kHz (85.3 ms) |
| Shared playout over 150 s | 50 drops, 48 repeats, no added silence, late chunks, snaps or underruns |

These are different points on the same timeline. The player accounts
for queued ALSA frames when scheduling each block. Neither the queue
length nor the difference between the two reported latencies measures
lip sync. The stock receiver reports zero additional output latency in
`/info`, which also does not measure sound at the listener. Compare both
outputs in the same browser with the same timed visual and audio cue
before choosing a correction. Advancing speech would worsen an early voice.

Two receiver-side problems surfaced during the test.

- **Output selection.** On two disconnects the receiver sent the first
  TCP FIN on port 7100. Core Audio switched to built-in output 1.29 s and
  0.41 s later. TCP flags alone cannot identify the RTSP request. The
  receiver used to close the connection on every TEARDOWN. It now logs
  the scope, stops just the named streams for an AirPlay 2 stream list
  and keeps the control connection available for another SETUP. A full
  session teardown still closes it.
- **Startup.** Frames arrived, a pause followed 72 ms later and the
  sender resumed 1.618 s after the initial frames with 180 ms of lead.
  The player took 482 ms to claim the output, 302 ms past the target.
  A successful wake now counts for up to three seconds during startup.
  A pause cancels the claim and clears audio. Resuming waits only for
  any remaining part of the original 400 ms. Claiming the output or
  ending the stream clears the wake. A failed wake can be retried.

**Mac trial.** No manual audio offset was applied. The receiver started
releasing the output 2 ms after a stream-only TEARDOWN for type 96.
After 25.534 seconds the Mac set up realtime ALAC again on the same
connection, with no second authentication. The listener confirmed that
the Mac stayed on the speaker and speech sounded better. The Mac still
requested 1,750 ms of lead. The previous build was restored after the trial.

The six output claims below are in log order. Lead is measured from the
first timed frames after any startup pause. Margin is the time left before
those frames were due when the receiver obtained the output.

| Stream | Lead (ms) | Time to claim (ms) | Margin (ms) |
|---|---:|---:|---:|
| 1 | 109 | 69 | 40 |
| 2 | 1,037 | 17 | 1,020 |
| 3 | 1,050 | 95 | 955 |
| 4 | 949 | 8 | 941 |
| 5 | 803 | 45 | 758 |
| 6 | 50 | 542 | −492 |

No buffer underruns, late chunks or clock jumps were logged. These
counters cannot detect a missed beginning when the first output claim
is late. On stream 6 the input format appeared 1,647 ms before the first
timed frames. There was no intervening startup pause, so the first wake
was sent only when those frames became schedulable.

**Follow-up, tested offline.** If the first realtime frame contains
decoded samples and lacks a timing anchor, it can now trigger the wake.
Only timed frames can request the output. A failed or expired wake is
retried. Buffered streams keep their existing behaviour. Check the
`woke speaker while waiting for timing` event on hardware and measure
the margin again with a known audio onset.

The 2 ms above excludes any delay between pressing pause and the Mac
sending the request. Neither the absolute audio/video offset nor a
comparison with stock playback was measured. For that comparison, play a video containing
simultaneous clicks and visual markers in the same browser on both
outputs. Check several markers before and after a ten-second pause, then
repeat after a seek. Record a constant offset separately from drift.

## Switching between AirPlay and Sendspin

In a Music Assistant transfer on the A100, AirPlay received Pause and
kept its output open until the sender disconnected. Both receivers use
Libre source 31. Libre granted Sendspin focus without sending the old
receiver a stop callback. Sendspin took 30.91 s from reporting Playing
to opening the PCM. By then the stream had ended with 765 late chunks
and zero audio frames written.

The two processes now coordinate **before** `PlayMySource`. The incoming
receiver locks `request` in `/tmp/ls9-output` and waits for `owner`. The
current receiver checks for a request between audio blocks or during
pause. It reports Stopped, closes the PCM and disconnects its source
before dropping `owner`. That ordering keeps a late AirPlay teardown from
disconnecting the new stream. A real Libre stop still follows the
existing `NotifyPlaybackStopped` path. A local switch does not arm
Sendspin's automatic resume after a stock renderer exits.

The files contain no state. The kernel releases the locks on exit.
Local coordination and opening a busy PCM each have a separate 500 ms
retry budget. Normal writes still block to pace playback.

**Checks on 2026-12-28.** Two processes on the development Mac with
simulated Binder and PCM took 16 ms to switch during playback, 113 ms
from pause and 6 ms after the owner exited in one run. Both handoff
tests passed on the A100 using its kernel locks and simulated Binder
and PCM. After deployment, Sendspin reconnected to Music Assistant
and the experimental AirPlay receiver answered `/info` on port 7100.
These checks do not measure audible switching time.

### Music Assistant transfer trial

The listener switched from Sendspin to experimental AirPlay and back.
AirPlay stayed silent. Sendspin resumed with 33.3 seconds of source PCM
and no late chunks. Aligning the two logs by process start ticks gives
these approximate times relative to the first timed AirPlay audio.

| Time | Observation |
|---:|---|
| 0 ms | Buffered stereo ALAC at 44.1 kHz. First frame already 503 ms late |
| +219 ms | The controller sent Resume to the paused Sendspin receiver |
| +226 ms | Sendspin forwarded Play to Music Assistant |
| +585 ms | Sendspin released its claim following a local request |
| +650 ms | AirPlay opened the output |
| +10,657 ms | 975 late chunks, 484,352 silence frames and zero source frames |

The output switched successfully. The logs could not establish why the
sender timestamps remained behind the playback clock.

### Late startup recovery

With timed frames available, AirPlay now reserves the local output before
waking the speaker. This gives Sendspin time to disconnect its controls
before Wake can trigger Resume. An early wake for untimed realtime audio
is allowed only while the local output is free. Pausing or ending during
the wake interval cancels the reservation.

At startup and every five seconds, `airplay2: timing` reports the age and
offset of the PTP clock sample, time to the anchor, RTP distance from the
anchor in source samples, sample rate, frame lead and pending frames.
Lead is measured before any local shift. The first audio log gives the
ALSA queue depth and offset within the rendered block.

If no source frame has played, new chunks remain late for at least 500 ms
of playback time and their timestamps advance by at least 250 ms, the
receiver can move subsequent audio to a local timeline. It adds 200 ms
of headroom to the measured lateness, once, for lateness up to two
seconds. The shift preserves frame spacing but can put the speaker
behind video or other receivers. Already discarded frames stay discarded.
A pause, flush, takeover or stream end clears the correction.

All 209 player tests passed under ARMv7 emulation. The A100 ran the
19 AirPlay runtime, session and handoff tests with simulated audio.
Both supervised processes then started from the verified RAM build.

**First live retest.** The previous receiver released without forwarding
Resume. AirPlay applied a 962 ms shift and rendered 9,040 frames (188 ms)
before running dry. Over 20.08 s the RTP timestamps advanced by only
481,888 samples at 44.1 kHz (10.93 s). The PTP offset moved by 3.5 ms.
This is a sustained throughput problem. Adding a fixed delay cannot
compensate for it.

**Check CPU headroom before interpreting timing.** Both LS9 cores were
saturated even at idle. Disconnected maintenance commands had left
spinning shell processes behind. The idle counter in `/proc/stat` was
flat for several minutes. After stopping only verified childless helpers
from the abandoned sessions it advanced by 595 of 607 CPU ticks in a
three-second interval. Keep maintenance connections short and verify
that the helper exits. Replacing the maintenance shell with its command
using `exec` left no spinning helper in the follow-up check.

**Successful retest on the same build.** The listener confirmed playback
through Sendspin → AirPlay → Sendspin. Neither receiver forwarded a
spurious Resume. The local reservation took 66 ms. AirPlay rendered
about 69 s of stereo audio with no recovery shift. From the first output
block through teardown, the late chunk and underrun counts did not
increase. The previous five underruns were still in the process totals.
The return to Sendspin produced another 30 s of audio with zero late
chunks or underruns. This trial supports CPU starvation as the reason
for sustained silence. It did not exercise the fallback under normal load.

**Startup remains worth measuring.** The first timed frame was 483 ms
ahead and the output opened 548 ms later. The recorded 37 skipped samples
were only the offset in the first chunk used. Whole chunks that expired
before the first write are missing from that figure. Measure the full
startup gap separately from steady playback before shortening the wake
interval. The PTP offset also changed by about 100 ms over the first
ten seconds after a long idle period.

### Measuring AirPlay startup

The follow-up diagnostics separate startup from later packet loss. A
sender pause, flush, teardown or handoff finishes the current run and
clears its AirPlay counters. Sendspin keeps its existing statistics.

| Log field | How to interpret it |
|---|---|
| `first_block_margin_us` | Original first frame deadline minus the first output block's estimated DAC time, including the ALSA queue. Positive means time left to wait, even if the whole first block contains silence. |
| `startup_skipped_frames` | Decoded 48 kHz stereo frames skipped before the first source sample. Includes complete chunks that expired in the queue, late arrivals rejected before onset and the offset within the first chunk used. Divide by 48 for milliseconds. |
| `shift_us` | Local recovery delay added to subsequent frames. The original margin stays unchanged. |

These counters cannot identify missing packets that never reached the
decoder, silence in the recording or muting downstream of ALSA. Compare
a cold start, a transfer while the previous receiver holds the output,
and a pause followed by resume. Include the first PTP sample age and
check how the offset changes after a long idle period.

**Music Assistant transfers from paused Sendspin.** Two buffered 44.1 kHz
ALAC starts on the same A100 gave less lead than the earlier 483 ms run.
Both kept the original timeline (`shift_us=0`).

| Run | Lead at audio loop | Local reservation | First block margin | Skipped 48 kHz frames |
|---|---:|---:|---:|---:|
| 1 | 379 ms | 31 ms | −141.5 ms | 6,792 |
| 2 | 379 ms | 88 ms | −174.4 ms | 8,370 |

Even an instant reservation would leave less than the 400 ms wake
interval before claiming the source. USB captured the second transfer.
After Wake, the amplifier unmuted at +896 ms and volume returned with
the A100 radio unmute at +1,101 ms. These are controller events. They
cannot establish the exact audible loss. Waking earlier alone might
still leave the output muted if unmute depends on the Playing report.

To find an earlier trigger, capture USB with the existing
[clock procedure](../ls9-player/README.md#measuring-playback-startup)
and run `python3 tools/playback_timing.py report --airplay PLAYER_LOG USB_LOG`.
The AirPlay log needs the `stage=` lines and `dac_us` on the first block.
The tool adds the signed original margin to that block's estimated DAC
time to recover the sender deadline. All runs share a single timeline
relative to the first deadline. USB events include other sources too.
Setup and transport markers only log timing. A connection or volume
update alone must never take focus or resume a paused queue.

The listener did not notice clipping. To check for silent lead-in, the
probe inspects decoded stereo frames before the queue can discard them.
`nonzero_due` is the scheduled time of the first nonzero sample and
`signal_due` the first sample exceeding −60 dBFS on either channel.
Both use the original timeline before recovery. The scan stops on that
threshold or after ten seconds. Only timestamps are logged. The threshold
helps distinguish low-level noise from a stronger signal and does not
measure audibility.

**Two further transfers with the probe.** Times in ms relative to the
first frame's original deadline. Negative times are early.

| Event | Brief gap heard | No gap reported |
|---|---:|---:|
| Buffered audio TCP connected | −3,021 | −3,086 |
| Play anchor received | −397 | −399 |
| First sample above −60 dBFS due | +0.46 | +0.60 |
| Output claim started | +61 | +100 |
| First DAC block | +160 | +117 |
| Skipped frames | 7,676 | 5,623 |

Both missed signal with no recovery shift or observed underrun. The
second claim took about 17 ms versus 99 ms on the first. Only the first
had concurrent USB coverage. The A100 radio muted at −4,431 ms, the amp
unmuted at +610 ms, volume returned at +817 ms and radio unmuted at
+833 ms. The gap between sources starts before AirPlay even connects.
Preserving its first frames can address only part of that gap.

The offline `buffered_transfer_can_prime_silence_without_moving_the_first_sample`
test runs the real playout code on synthetic PCM. Moving the measured
output setup cost to TCP accept gives zero skipped frames in both replays
and starts within half a sample of the original deadline. This assumes
unchanged setup cost and does not simulate the controller.

### Guarded buffered preparation

On source 31, Sendspin offers a handoff for four seconds after a server
pause. This covers the measured 1.4 s gap to the incoming connection.
Playing, a speaker pause, an expired offer and an idle output do not
qualify. The normal handoff on timed audio remains available.

Only a buffered audio connection from the control peer tries the early
path. It holds a shared lock on `request` and an exclusive lock on
`prepare` for up to 200 ms. The shared lock lets the existing renderer
keep playing. Sendspin checks for a resume first. If still eligible it
grants the transfer, closes PCM and disconnects the source. The length
of the locked `owner` file records unavailable (0), offered (1) or
granted (2). Losing the owner lock alone cannot grant a transfer.

After acquiring the released output, AirPlay sends Wake, keeps the
400 ms settling interval and plays silence until timed samples are due.
No offset is added to the sender clock. Pause, flush, stream teardown,
a competing handoff or five seconds without timed audio cancel preparation.
Controller echoes during preparation do not send play commands to either
queue. If the early claim fails, timed frames follow the normal path.

Check for `stage=early_wake`, USB unmute before the first deadline,
`startup_skipped_frames=0`, `shift_us=0` and no unexpected Sendspin
Resume. Once primed, `first_block_margin_us` measures the first output
block after timed PCM arrives. Earlier silent blocks have no target yet.

The temporary A100 build passed 218 player tests under ARMv7 emulation
and the on-device self-test. Both supervised processes ran the verified
binary and Sendspin reconnected.

**Live Music Assistant retest, 2026-12-29.** Both transfers from Sendspin
to buffered AirPlay and back used the paused-owner grant. The controller
settling interval remained 400 ms. Both streams were 44.1 kHz stereo ALAC.

| Receiver measurement | First transfer | Second transfer |
|---|---:|---:|
| Wake before first frame deadline | 3,242 ms | 2,991 ms |
| Margin after timed PCM arrived | 292.6 ms | 288.4 ms |
| Skipped startup frames | 0 | 0 |
| Local timing shift | 0 ms | 0 ms |

Both first writes containing audio started at source frame zero. Adding
the queued frames and in-block offset at 48 kHz to the render timestamp
places the first sample within about 1 ms of its deadline in both runs,
at log precision. Normal clock corrections continued. Neither receiver
logged a timeline jump, late chunk or underrun. Sendspin reclaimed the
output twice without forwarding an unexpected Resume.

The USB capture ended before these transfers. The player logs establish
digital onset timing, but cannot confirm physical unmute, acoustic sync
or the length of the audible gap between sources.

### Music Assistant transfer gaps with USB

Three more round trips on the same build used Sendspin `--trace-start`
and the receive-only A100 USB log. The largest clock half round trip was
8.94 ms. All times below are milliseconds. The gap runs from the old
stream's End or Flush to estimated first source PCM leaving ALSA. It
excludes the time from the user's action to that event. USB timestamps
mark receipt of controller messages. Neither measures acoustic silence.

| Sendspin End → AirPlay | 1 | 2 | 3 |
|---|---:|---:|---:|
| End to sender connection | 956 | 1,022 | 1,116 |
| Connection to buffered TCP | 396 | 393 | 393 |
| Buffered TCP to play command | 2,595 | 2,648 | 2,742 |
| Play command to first rendered source PCM | 206 | 191 | 194 |
| **Total gap** | **4,153** | **4,254** | **4,444** |
| Amplifier unmute before rendered PCM | 1,790 | 1,820 | 2,004 |
| A100 radio unmute before rendered PCM | 1,585 | 1,616 | 1,782 |
| Original deadline relative to play command | −503 | +190 | +193 |
| Skipped source frames at 48 kHz | 33,952 | 0 | 0 |

Derive the AirPlay render estimate from the first audio log timestamp
plus the queue and block offset at 48 kHz. Map elapsed log time to the
speaker clock using nearby setup, wake, claim and play timestamps.
The `*_due` markers are deadlines and cannot calibrate log time.
The first transfer skipped 707 ms despite a successful guarded handoff.
Its first frame already appeared late when the anchor arrived. All
three used zero local shift. The guard solves late output acquisition
but cannot recover an expired timestamp without a sync tradeoff.

| AirPlay Flush → Sendspin | 1 | 2 | 3 |
|---|---:|---:|---:|
| Flush to stream start | 1,297 | 1,281 | 1,623 |
| Stream start to first PCM | 1,235 | 1,236 | 1,245 |
| **Total gap** | **2,532** | **2,517** | **2,868** |
| Amplifier unmute before PCM | 324 | 331 | 682 |
| A100 radio unmute before PCM | 120 | 108 | 459 |

Keep the 1,250 ms Sendspin lead. All returns preserved the first frame,
with only 108 ms of radio margin in the tightest case. In the other
direction the radio was already unmuted 1.38–1.59 s before the AirPlay
play command. Prioritize the wait for that command.

**Hypothesis to verify on the installed Music Assistant version.** The
[development server](https://github.com/music-assistant/server/blob/dev/music_assistant/providers/airplay/stream_session.py)
waits for audio and a receiver clock projection. Its
[clock timeout](https://github.com/music-assistant/server/blob/dev/music_assistant/providers/airplay/constants.py)
is 2.5 s. The [sender](https://github.com/music-assistant/airplay-cli/blob/main/src/ap2_client.c)
uses a special path for Shairport Sync. Our RevoxA100 receiver follows
PTP passively and sends no Delay_Req. Check the sender's clock readiness
and audio readiness times before changing protocol behavior. Also log
raw versus smoothed PTP offset to distinguish a stale receiver estimate
from an early sender deadline on the first run.

## Stock A100 Bluetooth negotiation (2026-12-30)

The stock receiver on LS9 build 3957 offered the iPhone **one SBC sink**.
The phone had no AAC option. A receive-only observer on the A100 followed
AVDTP during a reconnect with the existing pairing. It logged codec
fields and packet statistics only. No persistent changes were made.

| Exchange | Observation |
|---|---|
| Discover | One available sink, SEID 1 |
| Get Capabilities for SEID 1 | SBC `3f ff 02 fa`, bitpool 2–250 |
| Set Configuration from iPhone, accepted by A100 | SBC `21 15 02 35`, bitpool 2–53 |
| Media | 44.1 kHz joint stereo, 16 blocks, 8 subbands, loudness allocation, bitpool 53 |

The first frame header in each of 1,647 packets gave the same bitpool.
Every media payload length matched the frame count times 119 bytes
(13,176 frames total). The encoded rate was
`119 × 8 × 44100 / (16 × 8) = 327993.75 bit/s`, excluding transport
overhead. This matches the [Bluetooth SIG high-quality SBC setting, Table 4.7 and Appendix B.9](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/a2dp_v1-4-1_1752513648/A2DP_v1.4.1/out/en/index-en.html).
Raising the receiver's advertised maximum would not raise the phone's
chosen maximum here.

### Why the AAC decoder stayed unused

The live `bluetooth.default.so` matched all three extracted images
(SHA-256 prefix `9dc82582a5ecbe4b`). In the Thumb registration path:

- The load at `0xb66fe` resolves through `0x1c04fc` to `bta_av_a2d_cos`.
  The first callback is `bta_av_co_audio_init` at `0x8a150`.
- The registration calls at `0xb67f2` and `0xb6874` pass indices 1 and
  2. Index 1 uses `bta_av_co_sbc_sink_caps` at `0x1ab1be` and builds
  the exact SBC fields seen above. Index 2 returns failure before a
  second stream can be registered.
- A separate table, `bta_avk_a2d_cos`, has an initializer at `0x90e38`
  that can build AAC capabilities. The active path does not use it.
  The `AUDIOFORMAT` handler in `libbluetooth.so` reads the current
  format and sends a LUCI `0xd1` reply (`0x1296a–0x129ca`).
  No codec selection setting was found.

The [independent receiver](#aac-lc-negotiation-and-decoding) advertises
a second endpoint. The stock service on the A100 still owns Bluetooth
and continues to offer only SBC.

### Independent Bluetooth receiver

Keep the stock receiver as the
reference for pairing, controls, gain, timing and reconnection. A change
to the stock AAC registration would still leave us dependent on the
vendor stack and would tell us little about controlling the radio.

The opt-in `bluetooth` feature builds the [receiver](../ls9-player/src/bluetooth.rs).
`SbcConfig::parse` takes the negotiated Media Codec value. Pass complete,
unfragmented media payloads after RTP removal to [`SbcDecoder::push`](../ls9-player/src/bluetooth/decoder.rs).
It checks frame boundaries, parameters, bitpool and SBC header/side
information CRCs for the whole packet before advancing the filters.
The bitpool can change between frames.

The decoder feeds the existing 48 kHz stereo S32_LE `Playout` queue.
48 kHz input bypasses resampling. At 44.1 kHz a [96-tap converter](../ls9-player/src/bluetooth/rate.rs)
keeps phase and history between packets, with 48 input samples (1.09 ms)
of lookahead. Call `finish` once to drain it at a clean end. Deadlines
use the first timestamp plus the cumulative output sample count. Start
a new decoder after a discontinuity. A future transport must still
handle sender clock drift and packet timing.

The SBC codec uses only the Rust standard library. The stock stack still owns
the [88W8887 radio](HARDWARE.md), pairing, negotiation and remote controls.
Enabling this feature alone leaves live Bluetooth playback unchanged.

#### Exclusive Bluetooth startup

The target is one Bluetooth host on the existing Marvell driver and
controller firmware. Leave `MessageBoxHandler` running for shared speaker
controls. Starting a second host against the live stock stack or restarting
the handler to free the controller would risk another loss of controls.

The replacement uses the kernel's HCI user channel directly. The Rust
host owns pairing, signalling, remote control and audio. LUCI checks the
stock setting during migration. There is no stock Bluetooth audio route
or fallback. The opt-in player build has three LS9 diagnostics.

| Command | Behavior |
|---|---|
| `bluetooth-check` | Read the stock setting first. Refuse unless it explicitly reports zero. Check for one shared handler, no stock HCI worker, idle PCM, both control listeners and exactly one down controller at index 0. Never bind |
| `bluetooth-probe` | After the same checks, request the exclusive [HCI user channel](https://manpages.debian.org/unstable/libbluetooth-dev/hci.7.en.html) once. Recheck services, read [local version and buffer sizes](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core-61/out/en/host-controller-interface/host-controller-interface-functional-specification.html) and release the descriptor. Verify the idle state on success |
| `bluetooth-cycle` | Run two separate claims with the receiver's volatile initialization. Verify inquiry and page scans are off after reset, configure the controller, reset again, release and check for idle on each pass. Require matching version and ACL limits. Stop on the first failure. Never enable scans, pair or open PCM |

None changes the stock setting, loads a driver, starts discovery,
reads bonds or pairs. The supervisor rejects all three commands. The
[ownership code](../ls9-player/src/bluetooth/controller.rs) uses a simulated
radio in tests. The [LS9 backend](../ls9-player/src/sys/bluetooth.rs)
reads the setting over loopback LUCI. It fails closed if the value
cannot be confirmed. See the [rollback rehearsal](LS9_BT_ROLLBACK.md).

On 2026-12-31 the temporary ARMv7 build ran `bluetooth-check` on an
idle A100. It reported `BT_CONTROLLER=3` and exited with status 1 before
opening an HCI socket. The shared handler and LUCI PIDs stayed unchanged.
Before and after the check, the stock HCI worker and local BLE connection
were present, LUCI anonymous memory was 956 KiB and both control paths
reported volume 20. The temporary binary was removed. The exclusive
probe has only been tested against a simulated controller.

On 2027-01-01 a static ARMv7 Bluetooth-only test binary ran from tmpfs on
the A100. All 13 selected controller and runtime tests passed with
simulated HCI, PCM and focus. The cycle tests covered two successful
claims, a busy second bind, unexpected scanning, failed simple pairing
setup, a controller still up after release and changed buffer limits.
The read-only cold-start monitor correctly rejected the active stock
worker and BLE peer. The release binary's `bluetooth-cycle` command
exited with status 1 at the mode check (`BT_CONTROLLER=3`) before
opening HCI. Both controls reported volume 19, PCM stayed closed at
the checks, the original handler and LUCI PIDs remained in place and
both temporary binaries were removed. Physical reacquisition by the
Rust host remains unverified.

**Candidate persistent change, awaiting approval.** The proposed boot test
changes only `BT_CONTROLLER` (NV item `0x44`) from 3 to 0 and requires a
reboot. Stock Bluetooth would be unavailable. Stock initialization is also
what loads `bt8xxx`, so in mode 0 there is no radio until the player loads
the driver itself ([mode table](#bluetooth-controller-ownership-2026-12-30)); that step
is not implemented yet. A reboot alone would keep
the new value. Before writing, verify a recovery route independent of
LUCI and the temporary player, including the ability to restore 3 and
reboot if network controls fail. Temporary SSH does not survive a reboot.
Keep the original pairing database untouched and avoid pairing the phone
during the trial. Check the two control interfaces and watch LUCI memory
for at least 15 minutes after boot before attempting a radio bind.

#### RAM-only iPhone trial on p3957

**No verified handover of the built-in controller yet.** With the A100
idle, two reads returned mode 3. The stock HCI worker, local BLE peer
and both speaker controls were present. Linux exposed only `hci0` and
the `bt8xxx` module. USB interfaces used `hub`, `cdc_ether` and `usbhid`.
Neither a registered USB Bluetooth driver nor a second controller was
visible. The [rear service USB](HARDWARE.md#a100-usb-boot-evidence)
connects to the A100 controller console. No command was sent to change
the radio, the paired devices or the speaker configuration.

The [command replay](../tests/test_ls9_bt_commands.py) runs the matching
`libbluetooth.so` Thumb dispatcher at `0x12454` with Unicorn. It substitutes
external calls, including the NV writer. It runs the actual disconnect,
playback exit and GATT finalizer functions. A fifth case enters the
source-switch callback directly with a simulated connected A2DP sink.
It requires the private p3957 image and skips cleanly without it. LLVM
disassembly and the replay agree on the following call boundaries.

| Candidate | Observed path | Implication |
|---|---|---|
| `OFF` / `ON` | `0x12948` disconnects and exits playback. `0x12908` initializes playback and notifies the stack | No direct adapter release or acquisition observed |
| Source switch | `OnSourceSwitchEvent` at `0x15dec` sets `BTSourceSwitch=1`, requests STOP, notifies the stack and calls `DisconnectBTDevice` | The connected A2DP sink at object offset `0xc0` gets the disconnect call. Playback control follows. The callback never directly requests adapter shutdown |
| `DISABLEBLE` | `0x12c40` calls `Finalize` at `0xfea8`. It unregisters two GATT roles and cleans up the profile stored at object offset `0x6c` | `BleInitialize` obtains this profile using the string `gatt` at `0x1d3de`. The top-level adapter interface is separate at `0xbc` |
| `BTOUT` | `0x12b06` requests NV item `0x44` be set to ASCII zero | Persistent, excluded from a RAM-only trial |
| Stop or replace the shared handler | [Restart-only trials](#instrumented-restart-and-ble-control-channel-2026-12-31) lost the control tunnel and rebooted the LS9 | Keep the stock process and its BLE connection alive |

These are bounded observations. The simulated calls cannot establish
all downstream HAL effects. The normal player still requires the stock
stack to be disabled and a single down controller before a bind. An idle
PCM, a disconnected phone or a paused process does not satisfy those checks.

**Live baseline.** The [status helper](../tools/ls9_hci_trial.c) with
`--flags` opens an unbound socket, reads the kernel controller list and
exits without inspecting the stock process or pairing data. In three
RAM-only samples one second apart on the idle A100, the result was
`hci0 flags=0x5 up=1 running=1`. Both control paths reported volume 20
before and after. The PIDs stayed unchanged and the temporary file was
removed. Flags alone do not identify the owner.

**Stock Bluetooth to AirPlay, 2027-01-01.** The listener connected the
iPhone manually after the earlier speaker reset and heard both stages.
The controller reported source 19 playing, then source 1 playing and
finally source 1 paused. Whether the phone established a new bond was
not measured. Both receivers were stock.

A temporary ARM monitor in tmpfs repeated the same unbound controller
list query about every 20 ms while checking the original HCI thread and
PCM status. All 9,349 reads succeeded over about 189 s. The largest
sampling gap was 25 ms. Every observation showed flags `0x05` and the
same `hci_single_chan` worker. All 30 separate health samples showed
the local BLE peer and both control listeners. The handler and LUCI
kept their PIDs. Stock mode was 3 before and after. The monitor was
removed and issued no configuration writes or controller commands.

The PCM device closed for 3.046 s during the switch. It briefly
reopened, closed again for 7.040 s around a reported pause and reopened
for sustained AirPlay playback. These are sampled device-open intervals,
not acoustic measurements. The radio remained up through both gaps and
the final pause. No usable handover window was observed. Sampling cannot
exclude shorter transitions or establish socket ownership by itself.

Before any phone test on the built-in adapter, verify a reversible
release and reacquisition by the stock service while both controls
stay healthy. First test without pairing. The phone could replace its
stored bond for the same adapter even if the receiver saves nothing.
Keep the current pairing until that risk is explicitly accepted.

#### Controller lifecycle and local BLE continuity

The three p3957 libraries on the A100 matched the SHA-256 digests in the
[offline replays](../tests/test_ls9_bt_lifecycle.py). These run selected
Thumb functions with simulated threads, sockets, radio results and storage.
They establish separate control paths. A supported RAM-only handover from
the running stock application remains unverified.

* **Local control.** In `libbluetooth.so`, the adapter callback at
  `0x16240` clears the ready byte on OFF. On ON it requests the A2DP sink
  and both AVRCP profiles. Neither replay changed the saved local socket
  descriptor or GATT pointer. The local name setter and profile handlers
  were mocked. The BLE worker at `0x191e0` connects to `.ble_sys_ctrl`
  independently. With the ready byte clear, `LUCISend_response` at
  `0x19304` still consumed a synthetic reply. Its `SetCharacteristicValue`
  target at `0xf438` returns immediately in this image. This verifies
  local processing only. A wireless BLE connection would still need a
  functioning radio and GATT services.
* **Failure handling.** EOF and a read error both branch back to the same
  descriptor at `0x19346` without waiting or reconnecting. Initial socket
  or connect failure reaches `exit(1)` at `0x192ba`. Keep the original
  socket alive. These observations concern the handler side and do not
  establish the cause of the earlier LUCI memory growth. The matching
  [LUCI-side loop](#instrumented-restart-and-ble-control-channel-2026-12-31)
  explains it.
* **Stock adapter.** In `bluetooth.default.so`, notifying the stack via
  table offset `0x80` reaches an immediate return. The actual disable and
  enable entries queue work at `0x89a68` and `0x89950`. Their return
  values cannot certify completion. Both ordinary shutdown and simulated
  startup failure reach the config module shutdown at `0x59764` and the
  save call at `0x5a1c6` for `/data/misc/bluedroid/bt_config.conf`.
  The writer uses a `.new` file and rename. The replay intercepted the
  save before any file access. This rules out using normal shutdown as
  a guaranteed write-free test.
* **Radio transport.** The HCI shutdown path in the HAL closes the
  transport at `0x12c20a` and requests power off. Separately, the
  `libbt-vendor.so` replay opened, bound, closed twice and reopened a
  simulated controller. Each transport descriptor closed once. When the
  second user-channel bind returned `EBUSY`, operation 1 still returned
  zero and its completion callback reported failure. Require positive
  completion and independent controller checks before declaring recovery.
  Calling the vendor close alone would leave higher layers using the old
  transport.

For read-only checks, run `python3 -m tools.ls9_control_check HOST
--require-ble --samples 11 --interval 3`. Both control queries must succeed
and the connected local socket inode must remain the same across samples.
The inode stays in memory. Use `--require-stock` before and after a trial
to additionally require one stock HCI worker. Eleven consecutive stock
samples over about 33 seconds passed on the paused speaker. Both controls
reported volume 19. Follow-up checks confirmed mode 3 and both speaker
partners. No live controller release, handler restart or pairing was attempted.

#### SBC receiver pipeline

The [AVDTP sink](../ls9-player/src/bluetooth/avdtp.rs) accepts single-packet
signalling for SBC (SEID 1) and AAC (SEID 2), with one active stream.
An incoming OPEN waits for a separate
media channel before START. Suspend and disconnect clear only the
Bluetooth queue. The [RTP receiver](../ls9-player/src/bluetooth/media.rs)
handles the fixed RTP header, sequence and timestamp wrap, duplicate
suppression and one bounded fragmented frame following
[A2DP §§4.3.3–4.3.4](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/a2dp_v1-4-1_1752513648/A2DP_v1.4.1/out/en/index-en.html).
Short RTP gaps preserve sender time and restart the decoder. Gaps over
250 ms or a queue reaching one second start a fresh timeline.

The sender can also stop delivering media without advancing the RTP
clock or sending SUSPEND. In a replay, a 350 ms pause left every resumed
packet behind the render cursor. The receiver now starts a new timeline
when the queue is empty, the next packet would start more than 1 ms
behind that cursor and its new deadline is still ahead. The packet must
pass sequence, timestamp and codec checks first. The runtime test checks
that audio resumes on the original focus lease. The one-second stall
timeout still releases focus. These thresholds need live measurements.

#### AAC-LC negotiation and decoding

The phone chooses the codec. The [AAC endpoint](../ls9-player/src/bluetooth/aac.rs)
advertises `c0 01 8c 87 d0 00` after the media type and codec ID.
It accepts MPEG-2 or MPEG-4 AAC-LC, 44.1 or 48 kHz, mono or stereo, with
CBR or VBR and a maximum advertised bitrate of 512 kb/s. This ceiling
does not predict the phone's bitrate. Invalid configurations leave SBC
available. Reconfiguration can change settings on the open endpoint.
Changing codecs requires releasing the stream.

Following [A2DP §4.5](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/a2dp_v1-4-1_1752513648/A2DP_v1.4.1/out/en/index-en.html)
and [RFC 6416 §6](https://www.rfc-editor.org/rfc/rfc6416.html#section-6),
the receiver expects in-band LATM configuration and a marker on the
final RTP fragment. It buffers one element of up to 2,048 bytes. The
implemented subset uses mux version 0 or 1, one program, one layer and
one 1,024-sample AAC-LC frame. The sample rate and channel count must
match negotiation. Extra data, CRC, HE-AAC and multiple subframes are
unsupported. A new START requires fresh mux configuration.

Symphonia decodes raw AAC access units. Bluetooth uses the same locked
decoder as AirPlay and builds independently of the AirPlay receiver.
Mono is duplicated. Both codecs use the same timeline, rate converter
and 48 kHz stereo output. In the simulated event loop, missing mux
configuration left audio focus untouched and a 350 ms delivery pause
recovered without a second focus request.

#### Single-phone Bluetooth host (2026-12-31)

The [packet interface](../ls9-player/src/bluetooth/host.rs) connects a
selected Classic Bluetooth peer to the negotiated sink in memory. It expects
an initialized controller with Secure Simple Pairing enabled. Pass the
selected peer and its incoming connection request to `Incoming::accept`.
After the matching status and connection complete events, feed H4 packets
to `Session::receive`, advance `tick` with monotonic milliseconds even
when idle, and drain `next_packet` after every input. Playback deadlines
use microseconds on the existing playout clock. Discard the session
after a failed send or terminal disconnect.

- [Pairing](../ls9-player/src/bluetooth/pairing.rs) requests Numeric
  Comparison with no bonding. A trusted display and explicit user
  confirmation are required. The request expires after 30 seconds.
  The host checks the controller's authenticated key type and encryption
  event. It does not retain link keys, read stock bonds or accept legacy
  PIN pairing. See [HCI commands and events](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core-60/out/en/host-controller-interface/host-controller-interface-functional-specification.html).
- [L2CAP](../ls9-player/src/bluetooth/l2cap.rs) accepts incoming Basic
  Mode channels. Discovery is available before authentication. Audio and
  remote control require encryption. Both configuration directions must
  complete. The receive MTU is 1,024 bytes. The host tracks controller
  credits, keeps one partial inbound frame and queues at most 32 outbound
  frames. A stalled channel setup or missing media connection closes the
  session after ten seconds. See [Core, Vol 3, Part A](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core-61/out/en/host/logical-link-control-and-adaptation-protocol-specification.html).
- [SDP](../ls9-player/src/bluetooth/sdp.rs) serves Audio Sink, AVRCP
  Target and Controller records. Service search, attribute reads and
  combined queries support attribute ranges and paged results. See
  [Core, Vol 3, Part B](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core-61/out/en/host/service-discovery-protocol--sdp--specification.html).
- [AVRCP](../ls9-player/src/bluetooth/avrcp.rs) sends press and release
  packets for play, pause, stop, next and previous. It accepts volume
  keys and absolute volume, mapping 0–127 to 0–100. A remote absolute
  change leaves the subscription pending for the next local change
  ([AVRCP §6.13](https://files.bluetooth.com/wp-content/uploads/dlm_uploads/2024/10/AVRCP_v1.6.3.pdf#page=94)).
  Only single-packet AVCTP control is implemented. Browsing, metadata
  and tracking acknowledgements for outgoing keys remain open.

The [simulated phone](../ls9-player/src/bluetooth/tests/session.rs) uses
synthetic controller events, SBC frames with the observed iPhone
configuration and fragmented AAC test signals. It exercises host
packet handling through stereo PCM.
The controller performs the actual pairing protocol over the air, which
the replay cannot verify. The [interactive receiver](#interactive-bluetooth-receiver)
is a separate command and stays off during normal player startup.

**Replay results.** On 2026-12-31 all 248 desktop player tests passed
with all features enabled, and 106 library tests passed under ARMv7
emulation with only Bluetooth enabled. On an idle A100 the same static
ARM test binary ran the 26 `bluetooth::` tests in 0.10 s from a temporary
RAM directory, then was removed. This verified execution on the LS9 CPU.
The tests used simulated packets exclusively. PCM was closed, the
shared handler and LUCI kept their PIDs, and `BT_CONTROLLER` remained 3.
Both control paths reported volume 20 afterward. The stock HCI worker
and local BLE control connection were present.

#### Interactive Bluetooth receiver

The opt-in command is `ls9-player bluetooth --peer XX:XX:XX:XX:XX:XX`.
It accepts the phone's Classic Bluetooth address in display order. It
requires an interactive terminal and the [exclusive startup checks](#exclusive-bluetooth-startup).
The command refuses stock mode, unknown settings and supervision.
It never changes `BT_CONTROLLER`, stops the shared handler, loads drivers
or reads the stock pairing database. Do not pair an existing stock phone
for an initial trial. Non-bonding mode cannot guarantee how a phone
will handle its previously saved pairing.

1. The [controller](../ls9-player/src/bluetooth/controller.rs) resets
   the exclusively owned adapter, reads its version and buffer limits,
   selects events and enables Secure Simple Pairing with readback. It
   sets the speaker class and local name `Studioart LS9 trial` before
   enabling inquiry and page scan.
2. The [event loop](../ls9-player/src/bluetooth/runtime.rs) allows 60 s
   for the selected peer to request a connection. It disables scanning
   before accepting, allows 10 s for connection setup and 30 s for
   pairing. A pending session command has a two-second deadline.
   The [terminal](../ls9-player/src/sys/bluetooth.rs) asks the user to
   compare both displays and enter the six digits including leading
   zeros. A mismatched or already queued line declines the request.
   The receiver handles one connection, attempts a reset on exit, closes
   its HCI socket and checks for a return to the idle state.
3. [Bluetooth audio](../ls9-player/src/bluetooth/audio.rs) requests the
   same source 31 lease as Sendspin and AirPlay on the first decoded
   media. The first deadline is 120 ms after arrival. This provisional
   lead and the target of two to three 1,024-frame periods in ALSA
   need hardware timing measurements. The initial software level is
   50 out of 100. AVRCP controls linear PCM gain independently of the
   speaker's DSP volume. The receiver sends no master volume writes.
4. Suspend and disconnect release focus. Denial, focus loss, a local
   handoff or a one-second stall past the last buffered deadline suppress
   further claims until a fresh stream. The receiver forwards transport
   keys to the phone while it holds focus.

The [runtime replay](../ls9-player/src/bluetooth/tests/runtime.rs) uses
the same loop with a scripted HCI device, virtual clock, simulated
terminal decisions, focus callbacks and a PCM backend that accepts
partial writes. It covers discovery timeout, missing command replies,
pairing refusal, suspend/resume, mute, handoff and output failure.
It does not exercise over-the-air pairing, real audio focus or audible
startup on an A100.

**Validation on 2026-12-31.** All 255 desktop player tests and 113
ARMv7 library tests passed. An idle A100 ran the 33 Bluetooth tests
from RAM in 0.23 s. Both `bluetooth-check` and the receiver with a
dummy peer refused stock mode before the HCI bind. Both temporary
directories were removed. The shared handler and LUCI kept their PIDs,
PCM stayed closed and both control paths returned volume 20.

A separate shell invocation of the stock `getenv BT_CONTROLLER` printed
3 and then exited with a segmentation fault after the receiver had
already exited. The cause is unknown. A read via LUCI independently
returned 3. No crash directory existed. The
[firmware trace](LS9_BT_ROLLBACK.md#why-the-player-stopped-using-getenv)
shows the stock client still has cleanup work after printing the value.
The player no longer launches it.

#### Sustained AAC replay

Run from `ls9-player` with the Bluetooth feature alone.

```sh
cargo test --locked --release --no-default-features --features bluetooth \
  --lib sustained_aac_playout -- --ignored --nocapture
```

The [AAC tests](../ls9-player/src/bluetooth/tests/aac.rs) strip the LOAS
headers from [synthetic FFmpeg fixtures](../ls9-player/src/bluetooth/tests/fixtures/README.md)
and compare selected output samples against FFmpeg decoding. A separate
desktop comparison used 0.8 s frequency sweeps at both rates with mono
96/192 kb/s and stereo 128/256/320 kb/s encoding targets. With the same
rate converter on both decoders, differences stayed below one 16-bit
sample step throughout. With FFmpeg's own resampler the largest difference
at 44.1 kHz was about 110 steps near the abrupt end of a sweep.
These comparisons measure decoder agreement on the same compressed input.

The timing test repeats 1,176 stereo access units
at each rate, splits payloads above 660 bytes, wraps the sequence number
and varies arrival by ±8 ms. It renders all available PCM, leaving the
44.1 kHz converter's 48 input samples of lookahead in place. The same
[virtual clock limitations](#sustained-sbc-replay) apply as for SBC.

**A100 p3957, RAM-only results.** Three runs of the static ARMv7 release
harness per condition, with audio output closed. Each replay processes
44.1 kHz first, then 48 kHz. A fresh process therefore includes first use
of the decoder and rate converter in the 44.1 kHz row. For the warmed
replay, the five other AAC tests ran first in the same process using
`--test-threads=1 --include-ignored --nocapture bluetooth::tests::aac::`.

| Input and condition | Audio duration | Elapsed per run | Access unit p99 | Slowest unit | Peak queued frames |
|---|---:|---:|---:|---:|---:|
| 44.1 kHz, fresh process | 27.31 s | 1.884–1.901 s | 1.965–2.181 ms | 18.767 ms | 6,688 |
| 44.1 kHz, warmed | 27.31 s | 1.867–1.880 s | 1.995–2.025 ms | 5.832 ms | 6,688 |
| 48 kHz, after 44.1 kHz in all six runs | 25.09 s | 0.872–0.881 s | 0.882–0.944 ms | 4.291 ms | 6,144 |

Every replay produced 1,310,668 and 1,204,224 frames respectively, with
zero late chunks, inserted silence or underruns. Timing includes RTP
assembly, decoding, conversion and any render work due. The lower maximum
after warmup suggests a startup cost. The test does not isolate the
specific initialization step or measure end-to-end Bluetooth latency.

All 41 regular Bluetooth tests, the sustained SBC test and the player
self-test also passed on the LS9. Both readiness and interactive commands
refused stock mode before binding. Temporary files were removed from
tmpfs. The shared services kept their PIDs and both controls reported
volume 20. The iPhone's codec choice and live playback remain untested.

#### Sustained SBC replay

Run the opt-in test from `ls9-player` with the release profile.

```sh
cargo test --locked --release --no-default-features --features bluetooth \
  --lib sustained_sbc_playout -- --ignored --nocapture
```

Each rate uses 1,176 synthetic RTP packets of eight SBC frames. The
sequence number wraps, simulated arrivals vary by ±8 ms and the renderer
works two periods ahead. The test checks the exact 48 kHz stereo output
frame count, a bounded queue, no late chunks, no silence inserted by the
renderer and no underruns. The virtual arrival clock is independent of
wall time. A slow CPU can still pass these correctness checks.

Elapsed time covers packet creation, decoding, conversion, rendering
and final drain. Per-packet timings include any due render blocks.
The test excludes real radio traffic, controller scheduling, audio
focus, ALSA and the physical speaker. It provides a throughput estimate
for this part of the receiver only.

**A100 p3957, RAM-only results.** Three runs of the static ARMv7 release
test on the LS9, after restoring normal idle CPU usage, gave these ranges.
The times are wall time per run and per packet, including scheduler delays.

| Synthetic input | Stereo output frames | Audio duration | Elapsed per run | Packet p99 | Slowest packet | Peak queued frames |
|---|---:|---:|---:|---:|---:|---:|
| 44.1 kHz joint stereo, bitpool 53 | 1,310,720 | 27.31 s | 1.929–1.938 s | 1.917–2.041 ms | 10.197 ms | 6,688 |
| 48 kHz stereo, bitpool 49 | 1,204,224 | 25.09 s | 0.925–0.928 s | 0.879–1.005 ms | 1.267 ms | 6,144 |

Both rates passed every run. The same test binary passed 34 Bluetooth
tests on the LS9, including the 350 ms delivery pause. The separate
player self-test passed. Both `bluetooth-check` and the interactive
receiver with a dummy address refused stock mode before the radio bind.
Temporary files were removed. The shared services kept their PIDs,
PCM stayed closed, both controls reported volume 20 and the paired list
still contained an A100 and a B100.

An earlier set of three runs under [background CPU load](LS9_BT_ROLLBACK.md#check-cpu-load-after-ssh-recovery)
took 3.87–3.92 s and 1.85–1.87 s respectively. The worst 44.1 kHz
packet took 29.72 ms, longer than the 23.22 ms of audio in that packet.
The simulated clock cannot establish actual device underrun rates.

#### Offline checks (2026-12-30)

- Run `cargo test --locked --no-default-features --features bluetooth bluetooth`
  in `ls9-player` for the regression tests. The synthetic iPhone configuration
  gave identical PCM in groups of one and eight SBC frames. After draining,
  147 SBC frames produced exactly 20,480 stereo PCM frames.
- A separate comparison with FFmpeg 9.1 used 60 synthetic frames with
  varying bitpools for each of 128 combinations of rate, mode, blocks,
  subbands and allocation. Peak absolute difference was under 3.1 units
  of signed 16-bit PCM. The 44.1 kHz reference used the same resampling
  filter calculated separately in double precision. FFmpeg is only a
  reference for testing. This was not a Bluetooth qualification test.
- The isolated codec and playout suites passed in a static ARMv7 build
  under emulation. See [on-device timing](#sustained-sbc-replay) above.
  Live Bluetooth audio through this implementation remains untested.

#### Bluetooth controller ownership (2026-12-30)

**Status.** A temporary ARM helper took exclusive ownership of `hci0`
on one idle A100. Stock Bluetooth returned on the first launch, with the
same adapter identity and pairing file. **The LS9 subsequently rebooted
unexpectedly.** The iPhone reconnected after that reboot. Long-term
recovery without a reboot is unverified. The trial used the running
driver and left `BT_CONTROLLER` at 3.

On the A100 running `3.8.13-mrvl`, `MessageBoxHandler` mapped the
Bluetooth libraries and ran the HCI threads even with the PCM closed.
`bt8xxx` and the Wi-Fi driver `sd8xxx` were both loaded. A temporary
static ARM probe made two local queries without binding the user channel.

| Read-only query | Result with the stock stack running |
|---|---|
| `HCIGETDEVLIST` on an unbound HCI socket | One controller, `hci0`, flags `0x05` (up and running) |
| Management Read Controller Index List (opcode 3, index `0xffff`, control channel 3) | Success, zero managed controllers |

This is consistent with exclusive userspace ownership. The index list
alone cannot prove it. [Linux also omits controllers during setup and configuration](https://github.com/torvalds/linux/blob/v4.9/net/bluetooth/mgmt.c#L357-L366).
That upstream source is a comparison for the vendor kernel. The strongest
evidence is the actual [HCI channel](https://manpages.debian.org/unstable/libbluetooth-dev/hci.7.en.html)
selected by the matching stock library.

The following Thumb offsets refer to the extracted files whose SHA-256
hashes matched the live copies. These are static observations.

- `libbt-vendor.so` (`16335cdb24e0`) opens an HCI socket at `0xe38`,
  binds a separate management socket at `0xd50`, and sets channel 1
  at `0xd00–0xd1a` for the controller bind at `0x1030`. The close path
  at `0xe84–0xe90` closes the saved descriptor.
- `libbluetooth.so` (`dc711ebfa398`) handles LUCI BT `OFF` at
  `0x12948–0x12968` with disconnect and playback exit. `ON` at
  `0x12908–0x12946` initializes playback and notifies the stack. Neither
  branch directly disables or reinitializes the Bluetooth HAL. Avoid
  `CLEARALL` (`0x12aaa`), which requests the bonded device list for
  clearing and writes the remembered peer setting.
- `MessageBoxHandler` (`43cd88a28895`) obtains the Bluetooth singleton at
  `0x10fc2` and skips audio attachment if it returns null. The two
  source-selection calls at `0x144ec` and `0x15192` also check for null.
  Stopping this shared process would affect more than Bluetooth.

**Candidate startup path.** [Libre's LS9 guide, section 5.21](https://fcc.report/FCC-ID/2ADBM-LS9-AC11DBT/2974256.pdf#page=41)
describes disabling Bluetooth with `BT_CONTROLLER=0`. The live value was
**3**. The [LibreEnv table](../tools/revox_cli.py) maps ID `0x44` to
that setting. In `libbluetooth.so`, `BtENVCheck` at `0x1181a–0x11848`
returns false on ASCII zero. `initialize` then exits at `0x110f0`,
before both the driver load and the HAL open. For value 3, the command
selected at `0x11230` loads `bt8xxx` with `mrvl/sd8887_bt_a2_new.bin`
and `bt_fw_serial=0`. The live sysfs parameter was unavailable. The selection in `initialize`
(`0x11214–0x11232`, re-checked 2027-01-01):

| NV `0x44` | Stock action |
|---|---|
| `'0'` | `BtENVCheck` returns false; `initialize` exits at `0x110f0` before the `insmod` at `0x11254`: no driver, no `hci0` |
| `'1'` | `bt8xxx` with `mrvl/sd8887_bt_a2.bin` and `bt_mac` from the factory (this firmware file is absent on p3957) |
| `'2'` | `bt8xxx` with `mrvl/sd8887_bt_a2_new.bin` and `bt_mac` |
| anything else, including `'3'` | `bt8xxx` with `mrvl/sd8887_bt_a2_new.bin`, no MAC override |

So mode 0 is not "stock Bluetooth off, radio idle": it leaves no
controller at all. The Rust host never loads a driver, and
`bluetooth-check` requires one controller at index 0, so a 3→0 trial would
fail its own precondition unless the player first loads `bt8xxx` with the
mode-3 parameters. A restore must write exactly ASCII `3`.

On the running p3957 unit, the installed `bt8xxx.ko` and
`sd8887_bt_a2_new.bin` matched the extracted files (SHA-256 prefixes
`c8a2de49834d` and `c861c0d9d29b`). The module was live and there was
one controller. This verifies file availability only. Avoid the image's
`/bluetooth/setup.sh`. It references the absent `sd8887_bt_a2.bin` and
can remount storage and write an address. Preserve the unit's own radio
identity when validating independent driver startup.

**Pairing and rollback.** The stock database resolves to
`/lsync/data1/misc/bluedroid/bt_config.conf`. It held one classic bond.
The file checksum was unchanged across the probe. No keys were exported.
The helper was removed and the service and player PIDs were unchanged.
Preserving stock bonds and using those bonds in a new stack are separate
problems. Re-pairing the same phone to the same controller could replace
the phone's saved bond even if the speaker's file remains intact.

#### Live ownership and automatic recovery

`/system/bin/startup.sh` starts `./MessageBoxHandler` directly from
`/system/bin`. The process inherits Android's property workspace. Its
descriptor points to a deleted file, so recovery must hold it open
**before** the original process exits.

The [one-shot helper](../tools/ls9_hci_trial.c) now permits only
`--flags` and `--check PID` outside its disposable test fixture. The remaining details
describe the historical experiment. **The service restart lost the
controller tunnel and was followed by an [unexpected reboot](#restart-without-claiming-bluetooth).**
Stopping the shared service also interrupts Bluetooth.
The helper verifies the executable, preserves its environment and
property descriptor locally and checks that the PCM is closed.

A separate worker requests stock shutdown, waits for the controller
to go down and binds the HCI user channel for 200 ms. It sends no
controller commands. The parent gives it seven seconds, then stops
the worker if necessary. After any worker exit the parent checks for
an existing service, makes at most two launch attempts and verifies
stable controller flags and the original adapter identity. This covers
worker failure. It cannot recover if the guard itself is killed.

| Live observation | Result |
|---|---|
| Before the stop | One stock process, PCM closed, HCI flags `0x05` |
| During our bind | User channel 1 on controller 0 succeeded, flags `0x05` |
| After close | Close returned 0, flags `0x00` |
| After automatic restart | New stock PID, flags `0x05`, same adapter, HCI threads and property workspace present |
| External checks | Same database checksum and one classic bond, NV value 3, temporary helper removed |

The helper did not issue a reboot, reload the driver, pair a device or
write NV settings. Its success criterion was only two seconds of stable
flags and adapter identity. The experimental network players were absent
before this trial, so coexistence with them remains untested.

The [Linux fixture](../tests/ls9_hci_trial.sh) passed on native ARM64
in a disposable Alpine 3.25 container with GCC and musl headers. It
refused an active PCM and restored a mock process after success, a
simulated busy socket, a crash and a hung worker. Use a native Linux
container because user-mode QEMU reports its own path in `/proc/PID/exe`.
The fixture also checks that both non-fixture builds refuse their
respective restart action before touching the service.

#### Reconnect and unexpected restart

The iPhone reconnected without pairing again and the listener confirmed
audio. On the LS9 clock, A2DP started at 11:44:06.832, AVRCP reported
playing at 11:44:06.862 and paused at 11:44:38.572. The stream stopped
at 11:44:42.102. The log belongs to a different process than the one the
guard launched. At 11:45:21 uptime was 277.70 seconds, down from over
16,000 seconds after the trial. That places a new boot around 11:40:43,
assuming the clock was stable. The operator did not restart the speaker.
The cause is unknown. No previous kernel log or reset reason was available.
The one recorded process crash was an earlier Telnet process.

The matching `luci_service` (`3894bc688521`) has a conditional 60-second
timer for LUCI `0x72` at `0x9bf8–0x9c18`. Its callback at `0xbbf0` sends
local `0x73` with `reboot` when the host does not respond. This is a
specific fallback after a reboot request. No capture establishes that
the timer fired or that a missing heartbeat caused this restart.

#### Restart without claiming Bluetooth

The A100 rebooted again with the HCI bind compiled out. The
[helper](../tools/ls9_hci_trial.c) built with `-DRESTART_ONLY` rejects
`--trial`. It restarted only `MessageBoxHandler`, leaving the controller
unclaimed for the same 200 ms. The guard saw the original adapter and
flags on its first launch attempt. The pairing file checksum matched
immediately afterwards. No pairing, NV write or speaker reboot was
requested.

Times are relative to the guard returning, with Linux uptime and boot ID
checked separately from the [USB ready message](A100_BOOT.md#ls9-handshake-and-audio-startup).

| Elapsed | Evidence |
|---|---|
| Before | Bluetooth idle, volume 20, both LUCI and port 50007 replied |
| 0–390 s | New handler PID, same Linux boot and companion services. All 40 LUCI volume queries succeeded. All 40 playback queries got connection refused. The local TCP listener for 50007 was missing. USB printed `LS9 Reboot OK` within the first second |
| ~400 s | SSH and LUCI started timing out |
| ~427 s | At kernel uptime 1466.36 s the OOM killer killed `luci_service` (PID 1040), with 128,360 KiB anonymous RSS and 237,744 KiB virtual size |
| 437 s | Same boot and replacement handler, both ports refusing connections. SSH confirmed the LUCI process had disappeared |
| ~453 s | Estimated new Linux boot from the next uptime sample. USB printed the ready marker again around 483 s |
| 498 s | SSH restored, new boot ID, uptime 45 s, new service processes, both replies back at the original volume and source. One classic bond remained |
| 498–918 s | Both control queries succeeded in all 43 samples after the boot change. The same processes remained up. Two independent SSH logins worked concurrently |

Monitoring ran for **15 min 18 s** after the helper returned. Across 26
separate SSH samples from uptime 81 to 456 s on the fresh boot,
`luci_service` stayed at 2,908–2,912 KiB RSS, 11 threads and 23 open
descriptors. The control queries continued during this period. The fresh stock
stack was observed for less than eight minutes.

This rules out a user-channel bind as a necessary condition for the
failure. The kernel identified the OOM victim. We did not record the
allocation history before the kill or the reset reason. The controller's
[missing network status timer](A100_BOOT.md#recovery-paths) can pulse
PB07 after 60 seconds without `0x7C`. The estimated reset was only about
27 seconds after the kill. The last successful status message is unknown.
The capture did not retain `Libre rst` and the SSH log stream could not
cover the network outage. Neither this path nor the LUCI reboot timer
above is confirmed.

The [tunnel](HARDWARE.md#traffic-observed-on-the-link) needs its own
recovery check. In the matching handler, `0x1288a` reads a remote message,
`0x128a0` parses the decimal port and `0x128b0` calls tunnel init at
`0x1b478`. It returns 1 immediately after `pthread_create` at `0x1b4ce`.
Registration or a success log cannot establish that the TCP socket is
listening. We could not tell whether the restart missed `Tunnel Start`
or the listener failed later.

#### Monitoring restart stability

Use the [root shell procedure](HARDWARE.md#root-shell-on-the-ls9) on
the identified speaker. During live checks, make SSH available to both
operators after each boot and verify a second login. Keep the known
host key in the local, ignored `fw/known_hosts`. Repeated Telnet checks
left busy shell processes on this build, including the SSH activation
shell. Those checks and the associated CPU load are a confounder in the
restart test. Use SSH for polling.

```sh
python3 -m tools.ls9_control_check SPEAKER_IP --samples 91 --interval 10
```

The [checker](../tools/ls9_control_check.py) compares kernel boot ID,
uptime and service PID/start ticks. It checks both TCP listeners via
`/proc/net` and reports LUCI resident memory, thread and file descriptor
counts, free memory and LUCI kills in the kernel ring buffer. Add
`--probe-controls` to query volume and playback on each sample. The
interval is a delay between samples. Outages, service replacement,
LUCI OOM evidence or a reboot fail the run even after recovery. Boot
IDs, track metadata and pairing data stay out of the report.

The checker also samples peak RSS, anonymous memory from `smaps`, CPU
ticks, UART0 bytes and aggregate TCP queues for established LUCI clients.
UART counters are cumulative. Worker ticks sum **currently live** threads
in each group and can drop when a client disconnects. The TCP figures
are kernel socket buffers, not the in-process queues below.

#### LUCI listener and queue lifetime

The installed binaries matched the local build 3957 images by SHA-256.
Addresses below are ELF virtual addresses with the Thumb bit cleared.

| Component | Observed path |
|---|---|
| `libluci_helper.so` (`0a6ddc0fe302`) | `0x6ab0` registers a shared transport listener with the service, then de-duplicates the process-local alert pointer. `0x6c28` and `0x6c74` deliver notifications to local listeners. |
| `luci_service` (`3894bc688521`) | `0xe214` indexes by message ID and compares Binder identities. A repeat increments a counter in the 16-byte entry. After inserting entries it calls `linkToDeath` at `0xe534`. The death callback at `0xe958` → `0xe818` removes the matching identity from each vector. |
| `libbinder.so` (`da60e52ee88f`) | The helper proxies call transaction 1 with flags zero at `0x88e0` and `0x8970` in the helper. Binder waits for a response via `0x183f4`. A known dead peer returns `-32` at `0x159f8`. A late death subscription can also return `-32` at `0x15a5c`. |
| `MessageBoxHandler` (`43cd88a28895`) | The callbacks at `0xcf24` and `0xd414` enqueue accepted events under a separate mutex at object offset `0x130`. The worker unlinks a node at `0x11678` and unlocks at `0x1169c` **before** dispatching the command, including tunnel startup. This queue lives in the handler process. |

**Service queue.** `0xbe9c` takes the queue mutex at offset `0xd4`,
allocates a 12-byte node, holds a strong reference and signals the
consumer. There is no depth check in that append routine. The consumer
at `0xa2f0` deletes the node and unlocks at `0xa428` before dispatch.
The notification paths `0xe960` and `0xea64` hold a different mutex
at offset `0x18` across the synchronous Binder call. A stalled listener
can delay dispatch and death cleanup while producers keep queueing.
A dead peer that promptly returns an error is a different case.

**Storage.** The mailbox setters at `0x9ac0` and `0xbd54` cap the value
at 5,120 bytes, reuse capacity and free the old allocation when growing.
TCP client traffic has another queue at `0xc648`. Each item holds an
8-byte descriptor and a byte copy. The worker at `0xc23c` frees both
after handling the item or drains pending items on exit. These paths
alone do not establish which allocations were resident during the OOM.

**Offline check.** With the local image and optional Unicorn available,
run `python -m pytest -q tests/test_ls9_luci_replay.py`. The [test](../tests/test_ls9_luci_replay.py)
executes the service's registration, death, queue and notification code
for one ID (`0x40`). It substitutes Android vectors, allocation, reference
operations, mutexes and Binder calls. It does not simulate the kernel,
real scheduling, network clients or total heap use.

- Death cleanup before or after replacement kept the new listener.
  Registering the same identity twice produced one entry with count two.
- A simulated failed `linkToDeath` left the old entry installed. Both
  callbacks were attempted on subsequent notifications. This requires
  a failed subscription and was not observed on the speaker.
- Pausing one notification allowed 40 more nodes to accumulate. After
  resuming, all 41 messages reached the replacement, all 40 pending
  nodes were deleted, the message references balanced and the two-byte
  mailbox value reused a single three-byte buffer in all three cases.

**Scale check.** On the healthy boot, between uptime 949.6 and 41,589.4 s,
UART0 RX rose from 72,741 to 3,079,676 bytes (74 B/s). The same LUCI
process still had 2,912 KiB current and peak RSS, 11 threads and 23 file
descriptors. At that rate, 427 s gives about 32 KB of input. Even with
one 44-byte message and one 12-byte queue node per minimum 10-byte
frame, the direct object and node storage would be under 180 KB before
allocator and reference overhead. The earlier 128,360 KiB anonymous
RSS was a single measurement at the kill. The traffic rate during that
failure and the starting RSS were never measured.

**Live comparison (2026-12-31).** On the same boot, seven samples with
volume and playback probes over 62 s all returned source 19 idle and
volume 20. Anonymous memory held at 964 KiB and peak RSS at 2,912 KiB.
The LUCI process accumulated six CPU ticks. At each sample one LUCI
client was established, with zero kernel queue bytes in both directions.
The probes run after the socket sample, so short spikes can be missed.
These results cover the healthy process only.

#### Instrumented restart and BLE control channel (2026-12-31)

**Mechanism (firmware, re-checked 2027-01-01).** In `luci_service`
(SHA-256 prefix `3894bc688521`, raw vaddr), the BLE receive worker's header
state logs "Receiving Header", calls `malloc(10)` at `0x7acc` and `recv`
for 10 bytes at `0x7aec`. When `recv` returns 0 (the local BLE peer
closed), it branches back to `0x7a90` without `free` and loops while the
descriptor stays positive. A closed peer therefore turns into a busy loop
that leaks one small block per pass, matching the CPU ticks and memory
growth below. Stock LUCI cannot survive its BLE peer closing, so a plan
must keep that socket open. LUCI accepts only the first peer (`0x777a`),
and the stock handler connects it in every mode.

**Keep the stock handler running.** The repeat linked the rapid memory
growth to the local BLE control connection. HCI ownership, phone pairing
and music playback were unnecessary. The earlier listener replay explains
how callbacks can stall. The live counters point elsewhere.

The A100 was idle on Bluetooth at volume 20. The restart-only build ran
once, with no user-channel bind. Stock HCI returned on the first attempt,
the adapter identity and pairing file checksum matched, and the temporary
helper was removed. The Mac recorded USB markers and polled over SSH.
This run used passive counters during failure, without repeated volume
or playback requests or a continuous log reader. Two bounded log samples
identified the busy thread. Times start at the guard's return.

| Time | Measured state |
|---|---|
| Before | LUCI anonymous memory 968 KiB, RSS 2,912 KiB. Both listeners present |
| 0 s | Handler replaced, original Linux boot. Anonymous memory already 6,948 KiB. Port 50007 gone, 7777 still listening |
| 0–82 s | 39 samples. Anonymous memory reached 157,164 KiB, growing at 1.79 MiB/s by linear fit. LUCI used 8,046 CPU ticks. Binder and dispatch each added zero ticks, UART added three, network workers one. UART received just 382 bytes. Both TCP queue counters stayed at zero |
| 84 s | First unsuccessful SSH sample. No subsequent pre-reset memory or kernel log was available |
| 146 s | USB `Libre rst`, the [controller's missing network status path](A100_BOOT.md#recovery-paths) |
| ~152 s | New LS9 boot estimated from 50.87 s uptime at the first successful SSH sample. USB `LS9 Reboot OK` followed at ~183 s |
| 203 s | Different kernel boot ID, both listeners back, anonymous memory 848 KiB. SSH reactivated for this boot and two simultaneous logins verified. The stock pairing database still held one bond |

Monitoring ended after 15 min 13 s with no further reboot. All 143
post-recovery samples showed both listeners. LUCI anonymous memory
settled at 944 KiB. The final check showed one connected local BLE
control socket and zero CPU ticks for unnamed workers. Both control
interfaces reported volume 20. The speaker remained idle on Bluetooth.

**Attribution.** A non-leader thread named `luci_service` went from zero
CPU ticks before the restart to 1,823 at the first thread snapshot.
The next snapshot showed 3,021 ticks. Filtering logcat by that process
and thread ID gave 2,586 `BLE_CONTROL` lines beginning with `Receiving`
and 1,836 beginning with `size` in a bounded read that included buffered
logs. These are counts, not rates. The checker now reports CPU ticks
for unnamed workers separately. The BLE socket count is for the local
control connection, independent of any phone connection.

**Firmware evidence.** The installed `libbluetooth.so` (`dc711ebfa398`)
and `luci_service` matched the local images. The stock handler's
`BleControllerSocketHandler` connects over a local stream socket.
LUCI accepts the peer and starts a detached receive worker. Its header
read loop allocates a fresh buffer each pass. On end of stream the worker
returns to the header state while the descriptor remains positive,
skipping the buffer release and the normal exit. This fits the log
messages, the CPU concentration and growth in anonymous mappings.
No live allocation trace or exact receive return value was captured.

The USB marker identifies the reset path. The earlier run captured
the OOM kill. This run lost SSH before an OOM kill could be verified.
Port 50007 also needs separate recovery, since it disappeared before
memory pressure became severe.

**Design consequence.** Preserve the local BLE peer and controller
tunnel when changing Bluetooth audio ownership. A replacement transport
must treat end of stream as disconnection, release pending buffers and
return to waiting for a peer. A successful HCI check alone cannot certify
recovery. Validate the new lifecycle offline before further live handovers.

#### Keeping shared controls available

An offline Unicorn replay of selected Thumb blocks in the matching
firmware compared `BT_CONTROLLER=3` and `0`. It mocked environment reads,
allocation, Android services and external calls. It tested the enable
decision and dispatch paths, without emulating the radio or running a
full Linux boot.

| Firmware path | Result |
|---|---|
| `MessageBoxHandler` at `0x10fb8` → `0xd6cc` | Registers the shared LUCI listener at `0xda12` and network listener at `0xdaa2` before obtaining the Bluetooth instance. The two runs built identical lists of 49 LUCI IDs, including volume `0x40` and tunnel `0x6f/0x70` for the simulated customer profile. |
| `libbluetooth.so` at `0x110ea` and `0x10fa0` | With zero the enable check returns early and the singleton accessor returns null. This skips the separate Bluetooth listener, including `0xd1` at `0x11b68`. |
| `MessageBoxHandler` at `0x10fca`, `0x144ec` and `0x15192` | Zero skips Bluetooth audio attachment and both source selection calls. Both runs reach the two AUX registrations at `0x11000` and `0x1101c`. |

**The local BLE peer does not depend on the mode.** `instance()` runs the
`BtSystemControl` constructor before `initialize()` reads `0x44`. That
constructor builds `BtSocketHandler` (`0x11090`), which starts the
`BleControllerSocket` thread at `0x17dac`. Its loop at `0x191e0` connects
to `.ble_sys_ctrl` unconditionally, and a failed connection ends the whole
handler with `exit(1)`. `luci_service` creates the server side at `0xb2d4`
without reading `0x44`. Earlier replays stubbed the constructor and missed
this. Expect one connected peer after a mode 0 boot. The second thread
started there, `BleSocket`, stays idle while NV `CastSetup` (`0x1a`) is
`false`, the A100 default. None of this has been observed on a mode 0 boot.

This makes the stock disabled-Bluetooth startup path a candidate for
retaining LUCI, volume and AUX while our player owns HCI. The player
would still need to handle Bluetooth-specific commands and state.
The `BTOUT` command writes zero to NV item `0x44` at `0x12b06` and
returns. It is persistent and does not directly release the live socket.
No configuration change was made. Verify restart stability and independent
rollback before trying that startup path on hardware.

#### Next steps for Bluetooth

1. Verify [independent rollback](LS9_BT_ROLLBACK.md#preconditions-for-any-future-write)
   before an approved [exclusive startup trial](#exclusive-bluetooth-startup).
   Start with the stock Bluetooth host disabled from boot. Keep the shared
   handler alive. Disconnecting an existing local BLE peer has a known
   failure path, and the peer connects in mode 0 too.
2. Confirm mode zero independently. Monitor both controls and LUCI memory
   for at least 15 minutes using `ls9_control_check` with
   `--after-boot "$BOOT" --require-no-stock-bt --samples 91 --interval 10`.
   This checks for zero stock HCI workers and one stable local BLE
   peer. It cannot certify radio availability. Load `bt8xxx` with the
   mode 3 parameters first, since mode 0 leaves it unloaded. If healthy, run
   `bluetooth-check`, then `bluetooth-probe`, then `bluetooth-cycle` with
   no phone connected. Stop on any failure, including a missing driver.
3. Match stock playback and pause, including speaker controls and the
   A100 pair. Verify the source-specific gain before comparing levels.
4. Repeat the iPhone negotiation test with both endpoints advertised.
   Record the selected codec. Compare quality at matched volume and measure
   CPU load, latency and dropouts before preferring either codec.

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
