# ls9-player

A temporary audio player for the Libre LS9 module in the Revox STUDIOART
A100, following [the LS9 plan](../docs/LS9_USERSPACE.md#first-implementation):
a [Sendspin](https://www.sendspin-audio.com/) player for Music Assistant on
the stock LS9 Linux. Rust. The standard library only, except for Sendspin's
cryptography and socket options: pure-Rust crates
([`snow`](https://crates.io/crates/snow) with RustCrypto primitives,
`sha1`, `sha2`, `socket2`), no C code.

So far it contains:

- **audio sources** behind one interface (`src/source.rs`): a `Source`
  runs on the `Host`'s core services (connecting to the output arbiter,
  opening the PCM output, the stop request, the log), and `run_sources`
  runs every enabled source in one process. Sources are build features:
  `sendspin` (default) gates the Sendspin module, the WebSocket code and
  its crypto crates. `cargo build --no-default-features` builds the core
  alone (tone, WAV clips, probe, supervisor, `clock`). The plan for
  AirPlay 2 and further sources is in
  [Audio sources for the LS9 player](../docs/LS9_SOURCES.md)
- the **player state machine** (`src/player.rs`), separate from the audio
  focus service and the PCM output, which plug in through the `Focus` and
  `Output` traits
- the parsers for the focus service's play control and volume callbacks
  (`src/control.rs`)
- the **Binder messages** for `libre.sourceswitch` (`src/binder.rs`): the
  service manager lookup, `PlayMySource`, `UpdatePlayerState`,
  `DisconnectMySource` and `NotifyPlaybackStopped`, and decoding of the
  listener's callbacks into player events
- the **Binder transport** (`src/transport.rs`): `BC_*`/`BR_*` encoding and
  parsing, the call loop with nested listener callbacks, reference-count
  acknowledgements and buffer frees, as AOSP's `binder_call` and
  `binder_parse` in ssclient do. `BinderFocus` implements `Focus` and
  queues callbacks as player events
- the **ALSA layouts** (`src/alsa.rs`): tinyalsa's `hw_params` and
  `sw_params` requests for 48 kHz stereo `S32_LE`, 4 × 1024 frames
- the **LS9 backends** (`src/sys.rs`, built only for 32-bit Linux):
  `/dev/binder` with its 128 KB receive mapping, and `AlsaOutput` on
  `/dev/snd/pcmC0D0p` with tinyalsa's prepare/write/underrun handling
- a **test tone** run (`src/tone.rs`, `src/session.rs`) that follows
  ssclient's `tone` mode and serves callbacks between writes
- a **WAV reader** (`src/wav.rs`): 48 kHz mono or stereo, 16/24/32-bit
  integer or 32-bit float, `WAVE_FORMAT_EXTENSIBLE`, streamed in 64 KB
  reads and converted to stereo `S32_LE`. No resampler yet: other rates
  are refused with a hint to convert (`ffmpeg -ar 48000`)
- [**crash recovery**](#crash-recovery-and-restarts) (`src/supervisor.rs`)
  checks output ownership and ALSA before clearing a stale source and
  retries failed receivers with bounded backoff.
- **Bluetooth** (opt-in `bluetooth` feature) includes a
  [single-phone host](../docs/LS9_SOURCES.md#single-phone-bluetooth-host-2026-12-31)
  with L2CAP, SDP, non-bonding pairing, AVRCP, SBC and
  [AAC-LC](../docs/LS9_SOURCES.md#aac-lc-negotiation-and-decoding) endpoints
  and [exclusive controller diagnostics](../docs/LS9_SOURCES.md#exclusive-bluetooth-startup).
  Run `cargo test --locked --no-default-features --features bluetooth bluetooth`.
  The [SBC](../docs/LS9_SOURCES.md#sustained-sbc-replay) and
  [AAC](../docs/LS9_SOURCES.md#sustained-aac-replay) replays measure decoding
  and rendering at both rates without opening audio or a radio.
  On the LS9, `bluetooth-check` reads readiness without claiming the
  radio. After stock Bluetooth is disabled, `bluetooth-probe` checks
  exclusive access and `bluetooth-cycle` initializes and releases the
  radio twice with discovery and connections disabled. Both use the
  kernel directly. The separate [interactive receiver](../docs/LS9_SOURCES.md#interactive-bluetooth-receiver)
  requires exclusive ownership and refuses to start while stock Bluetooth
  is enabled. It is experimental and has no automatic startup.
- fakes for tests (`src/fake.rs`, and `src/fake_binder.rs`, which plays the
  kernel, the service manager and `mediaserver`)

Byte layouts follow the LS9's 32-bit Linux 3.8 ABI and ssclient's C
sources. Tests check every ioctl number and structure offset. The desktop
tests run the whole Binder exchange against the scripted kernel: lookup,
grant, denial, nested and idle callbacks, one-way callbacks, the
interface query, failed replies, and tone runs with pause, resume and an
AirPlay-style takeover.

## On the speaker

Run from `/tmp` on the chief A100 (build 3957, Linux 3.8.13-mrvl) on
2026-12-22. `probe` found `/dev/binder` and `/dev/snd/pcmC0D0p`, and
`selftest` passed. `tone` with the defaults:

| Time | What happened |
|---|---|
| 0 ms | Lookup gives `libre.sourceswitch` handle 1. `PlayMySource(listener, 31)` |
| +9 ms | Granted (reply 1). `mediaserver` logs `isAllowed waiting for host`, then `PlayMySource playing … type - 31`. `UpdatePlayerState(0)` |
| +0.69 s | Listener callback 3, `OnVolumeChangeEvent "44"`, from `mediaserver` |
| 1.5–5.5 s | `hw:0,0` running as `S32_LE`, 48 kHz, 2 ch, period 1024, buffer 4096. All 192,000 tone frames written. **Heard on both speakers**: the Kleernet partner follows |
| +5.53 s | `UpdatePlayerState(1)`, then `DisconnectMySource`. `mediaserver` clears the source and logs `binderDied` when the process exits |

A 60 s `tone` run (`tone 31 60`) with the touch keys and the volume
knob, the same day:

| Time | What happened |
|---|---|
| 0.10 s | Granted, playing. Volume callback `44` |
| 4.48 s | Touch Play/Pause: `OnPlayControlEvent "PAUSE"`. The player stops writing and reports state 2 within 1 ms. The tone stopped |
| 9.27 s | Touch Play/Pause: `"RESUME"`, state 0. The tone came back after the paused stream was prepared again |
| 13.8–25.4 s | Volume turned down to 22, up to 92 and back to 38: 44 `OnVolumeChangeEvent` callbacks, about one per step of 2–4. The player records them and keeps writing full scale |
| 33.7 / 35.0 s | Pause and resume again, mirrored the same way |
| 46.5 / 48.5 s | `"NEXT"` and `"PREVIOUS"` arrive and are ignored (no playlist) |
| 67.5 s | 60 s of tone written (2,880,000 frames, the paused time added on top). Stopped and released |

No AirPlay session reached the speaker during that run. A second 60 s
run tested the takeover:

| Time | What happened |
|---|---|
| 0.08 s | Granted, playing |
| 7.06 s | AirPlay started from a phone: `mediaserver` logs `PlayMySource … current - <ours> type - 1` and asks the controller |
| 7.19 s | Our listener gets callback 1 (stop). The player closes `hw:0,0` and sends `NotifyPlaybackStopped`, which returns 0, 2 ms later. No `DisconnectMySource` |
| +60 ms after the request | `mediaserver` logs `SS Notify Playback stopage` and grants AirPlay (`playing … type - 1`). The player exits (`binderDied`) |
| 9.2 s after the grant | AirPlay releases the output itself |

So the Rust player hands over to AirPlay the way ssclient and the stock
renderers do.

**Crash test.** A `tone 31 60` run was killed with `SIGKILL` 5 s in,
while `hw:0,0` was running:

| Time | What happened |
|---|---|
| 0 | `PlayMySource(31)` granted. The LS9 sends the controller `IsAllowedRequest` 31 (MID 10), `Current Source` 31 (MID 50) and `Play Status` 0 (MID 51) |
| 5.2 s | `kill -9`. Within 0.2 s the process is gone and the PCM is `closed`: the kernel closes the device with the process |
| +0 ms | `mediaserver` logs `binderDied who = <ours> mCurrentSource = <ours>`. It sends nothing to the controller: no `Current Source` 0, no `Play Status` 1 |
| +60 s | AirPlay started from a phone. `PlayMySource … current - (nil) type - 1`: `mediaserver` had already cleared its current source. Granted in 40 ms, `Current Source` 1 and `Play Status` 0 go to the controller, and the PCM runs again |

A crash leaves the output usable: the next stock renderer gets it at once,
with no stop callback to the dead listener. Until then the controller still
holds source 31 as playing, with the amplifier unmuted and no audio.
A clean release (`UpdatePlayerState(1)`, then `DisconnectMySource`) sends
`Play Status` 1 and `Current Source` 0 instead.

**Supervisor.** `supervise tone 31 60`, then `kill -9` of the child 5 s in:

| Time | What happened |
|---|---|
| 5.31 s | Child killed while holding source 31. `mediaserver` logs `binderDied` at once |
| +250 ms | The supervisor claims source 31: `PlayMySource … current - (nil)`, granted in 10 ms. `Current Source` 31 goes to the controller |
| +0 ms | `UpdatePlayerState(1)`: `Play Status` 1. `DisconnectMySource`: `Current Source` 0. The supervisor exits |

So after a crash the controller gets the same stop and source-clear
messages as after a clean exit, about 260 ms later. No binder errors.

`kill` (SIGTERM) on the supervisor 4 s in: it forwards SIGTERM, and the child
reports stopped, releases and exits with code 0 within 20 ms. The supervisor
sees the release and does not need to recover. `kill -2` (SIGINT) on a bare
`tone` stops it the same way. The LS9's shell is `ash`, and its `kill -INT`
didn't deliver the signal, so use the numbers.

**First local clip (2026-12-23).** `test-clip` written on the desktop,
copied to `/tmp`, then `supervise play /tmp/ls9-check.wav`, twice:

| What | Result |
|---|---|
| Audio | All 432,000 frames (9.0 s) written, finished 10.6 s after start (1.5 s unmute wait, 0.1 s tail) |
| Channels | 440 Hz heard on the left speaker only, 660 Hz on the right only, then the chord on both. Left and right map correctly across the Kleernet pair |
| Controller | `Current Source` 31 and `Play Status` 0 at the start; `Play Status` 1 and `Current Source` 0 at the end |
| Process | VmRSS 264 kB, VmSize 768 kB, read from outside the process while playing |
| Exit | Clean, the supervisor needed no recovery. No binder or underrun errors |

No binder errors in `dmesg`. The kernel reports `VmSize` 616 kB for the
process. `VmRSS` and `VmHWM` read 4 kB both from inside and from outside
the process, so that counter can't be trusted on this kernel.

The first attempt failed: `PlayMySource` got `BR_FAILED_REPLY`, and
`dmesg` showed `refcount change on invalid ref 1` and `got transaction to
invalid handle`. The client had freed the lookup reply before acquiring the
handle. Freeing a buffer releases the references it carries, so the only
reference went with it. The client now acquires first and then frees, as
ssclient does. The fake kernel enforces this, and a test replays the failure.

## Commands

| Command | What it does |
|---|---|
| `probe` | Kernel, architecture, binary size, memory, and whether `/dev/binder` and `/dev/snd/pcmC0D0p` exist |
| `selftest` | Scripted handover against in-memory backends |
| `tone [source] [seconds]` | LS9 only. Claim the output (source 31 by default), report playing, wait 1.5 s for the unmute, play 440 Hz at −30 dBFS (4 s by default) on `hw:0,0`, report stopped and release. Stops early on a takeover, the stop key, or SIGINT, SIGTERM or SIGHUP, and mirrors pause and resume. Exit 3: no Binder or service; 4: denied |
| `play <file.wav> [source]` | LS9 only. Check the file, then play it like `tone`: claim, report playing, wait 1.5 s, stream, report stopped, release. Same stop, pause and takeover handling. Exit 2: unreadable or unsupported file; 3: no Binder or service; 4: denied |
| `sendspin [--name N] [--port P] [--state DIR] [--source S] [--no-speaker] [--no-wake-before-play] [--lead MS] [--held-lead MS] [--hold SECONDS] [--trace-start\|--trace-controls]` | LS9 only. Run a Sendspin player (see [Sendspin](#sendspin)). Defaults: the speaker's own name, port 8928, identity in `/lsync/ls9-player` (persistent; `/tmp/ls9-sendspin` where `/lsync` is missing), source 31, volume and mute through the speaker's control port. `--name` fixes the name, `--no-speaker` drops the control port. `--lead` (default 1250) and `--held-lead` (900) set the startup leads in ms, `--hold` how long an output stays held after a pause (default 240 s, 0 releases at once). Run it under `supervise` |
| `airplay2 [--name N] [--port P] [--state DIR] [--source S] [--no-speaker] [--no-mfi] [--hold SECONDS]` | LS9 only, feature `airplay2`. Run an AirPlay 2 receiver (see [AirPlay 2](#airplay-2)). Defaults: the speaker's name plus " (ls9-player)", port 7100, device ID and pairing identity in `/lsync/ls9-player` (`/tmp/ls9-airplay2` where `/lsync` is missing), source 31, volume and wake through the speaker's control port, a pause holds the output for 240 s. Run it under `supervise` |
| `clock` | Print Unix time in microseconds for every line of stdin during [startup measurements](#measuring-playback-startup). |
| `test-clip <out.wav>` | Write a 9 s channel check: 440 Hz left only, 660 Hz right only, then an A major chord on both, each at −24 dBFS. Runs anywhere |
| `supervise <command> …` | LS9 only. Run `ls9-player <command> …` as a child and pass its output through. Forward SIGINT, SIGTERM and SIGHUP to it as SIGTERM. If the child exits while holding the output and no other process has the PCM open, wait 250 ms, then claim the same source, report stopped and release. Exits with the child's code |

## Sendspin

`ls9-player sendspin` implements a Sendspin 1.0.0-rc2 player
(`src/sendspin/`, `src/mdns.rs`, `src/websocket.rs`):

- **Discovery**: its own mDNS responder advertises `_sendspin._tcp` (port
  8928, `path=/sendspin`) and shares UDP 5353 with the LS9's responders
  through `SO_REUSEADDR`. Music Assistant connects to it (server-initiated,
  the spec's recommended mode)
- **WebSocket** server side, refusing upgrades with an `Origin` header
- **Encryption**: `Noise_KKpsk2_25519_ChaChaPoly_SHA256` as responder,
  keyed by the published Sentinel PSK. The Curve25519 identity
  (`client_id`) is kept in the state directory with mode 0600, on the
  persistent `/lsync` partition by default, so the approval survives
  reboots
- **Device identity**: `client/hello` carries the speaker's own name
  (status JSON `Name` from port 50007) and a hardware MAC address
  (`device_info.mac_address`). It is the Ethernet MAC even when the
  speaker runs on Wi-Fi, because that is the device id AirPlay reports
  (`deviceid`, the RAOP name prefix) and the MAC Music Assistant keeps for
  the speaker's AirPlay player. Without an Ethernet MAC, the first
  interface that is up and has a hardware MAC is used
- **Unpaired access**: Music Assistant's operator approves the player once
  per identity; then it activates playback. Pairing is not implemented and
  is answered with `pair/abort`
- **Clock sync**: bursts of 8 `client/time` every 5 s into the spec's
  Kalman time filter (offset and drift)
- **Audio**: PCM at 48 kHz stereo, 24-bit preferred, 16-bit as the
  fallback every server must offer, so no decoder or resampler is needed.
  `stream/start` claims the output through the focus service.
  `stream/end` releases it unless the speaker requested a pause.
  Chunks are scheduled by their server timestamps. Each 1024-frame block
  is rendered for the moment ALSA
  will play it (`SNDRV_PCM_IOCTL_DELAY`), and the error is averaged over
  about 200 ms and corrected by dropping or repeating one frame per block,
  the spec's suggested strategy
- **Volume and mute** (`src/speaker_api.rs`, `src/sendspin/volume.rs`):
  the player keeps a connection to the speaker's control port (50007),
  reads its volume and follows the `0x29` push the speaker sends on every
  change (knob, app, AirPlay), and sets the volume with group 2 `0x2A`. It
  offers Music Assistant the `volume` and `mute` commands. The A100 has no
  mute, so mute is emulated as in the Home Assistant integration: the level
  is kept and 0 is set; unmute restores it. A volume command while muted
  only changes the level to restore, as the spec requires; turning up on
  the speaker while muted unmutes
- **Speaker controls** (`controller@v1` role): the speaker's own Pause,
  Resume, Next, Previous and Stop (touch panel, Studioart app) are sent to
  the server as controller commands, so Music Assistant's queue follows
  and shows the right state. After a pause from the speaker the server
  ends the stream, and the player keeps the output claimed (reported
  paused) for up to 10 minutes, so the speaker's Resume still reaches it;
  a resumed claim waits 15 s for the stream. A Stop releases the output.
  Without the controller role a pause only mutes in sync, and a stop makes
  the player leave its group. Losing the player role or its server connection
  releases even a paused claim. A new session starts with an empty buffer
  and its own queue of speaker controls.
- **Timing parameters** (`src/sendspin/stats.rs`): every chunk's arrival
  delay is measured from its `send_ahead`, as the spec defines it
  (`arrival - client_time(timestamp - send_ahead)`), over a 60 s window.
  `min_buffer_ms` starts at 300 and then follows the 99th percentile of
  that delay plus the local pipeline (110 ms: the 85 ms ALSA queue and one
  1024-frame block) and a 30 ms margin, at least 150 ms. Chunks the
  server sends faster than real time (less than half their length after
  the previous one: a buffer refill after an announcement, a start or a
  clear) give no sample. A new value is
  reported only after 30 s of samples, a rise after it held 5 s, a drop
  after 60 s, and nothing inside a ±20 % band. `required_lead_time_ms` is
  1250 from idle (wake, focus claim, controller unmute, ALSA), 900 while
  the output is held after a pause (controller unmute only, see
  [Pause hold](#pause-hold-2026-12-27)) and 250 while the output plays, so
  a seek or track jump restarts faster
- **Output delay**: `set_output_delay` is offered and the value is kept in
  `output_delay_ms` next to the identity, so it survives restarts as the
  spec requires. Playback runs that much ahead of the timeline, for
  Music Assistant's calibration or a manual offset
- **Connection health**: after the upgrade the socket has a 30 s read
  timeout (the server answers a time burst every 5 s, so silence that long
  means the link is dead), a 5 s write timeout, TCP keepalive (10 s idle,
  3 probes 3 s apart) and the DSCP EF mark, which puts the player's time
  requests in the Wi-Fi voice queue. A failed send ends the connection at
  once. Reads go through a 64 KiB buffer instead of one syscall per
  WebSocket header field
- **Several servers** (spec: Multiple servers): a new connection stays
  provisional until its first `server/activate`, and only the admitted
  connection reaches the speaker. Each activation is ranked (`playback`
  over `pairing` over none; between two empty sets the persisted
  last-playback server wins). Only a connection that loses gets a goodbye:
  `another_server` for a displaced one, `concurrent_attempt` for a
  rejected one. A newer connection of the same server takes over without
  a goodbye, because Music Assistant (aiosendspin) never redials a client
  that said `another_server`. A connection without an activation is
  dropped after 30 s, and at most 4 sockets are open. The WebSocket
  upgrade has 30 s in total. Audio beyond 60 s in the buffer is dropped. Before this, any
  WebSocket upgrade, even a port probe, displaced the live session with
  `another_server` and left Music Assistant unable to reconnect
- **Clock per connection**: every connection syncs its own time filter,
  and the audio thread switches to it on admission, so a new server (or
  Music Assistant after a restart) never starts on a stale offset. Time
  requests are stamped right before they are sent, not with the previous
  reply's arrival time
- **Faster correction**: errors above 2 ms are corrected with 5 frames
  per 1024-frame block (0.49 %, inside the spec's 0.5 % cap) instead of
  one; a 15 ms change settles in about 4 s instead of 15. A timed
  `stream/clear` trims a chunk that runs past the cut
- **Edge cases**: a stream whose output cannot be claimed makes the player
  leave the group instead of buffering unheard; `stream/end` raises the
  reported lead time in the same message flush, so a following start
  (a TTS clip) gets the full lead; a player role activated after the clock
  is synchronized gets its state at once; an in-place `stream/start` no
  longer resumes a local pause; audio of an inactive stream is discarded
  before it is validated
- **Logs**: every 10 s while streaming, a `net:` line with chunks/s,
  kbit/s, arrival delay (p50, p99, max), the smallest lead a chunk
  arrived with, the time-sync round trip and the clock error; an
  `audio: underrun` line when the buffer runs dry; and at the end of every
  session its length, how long before the end the last message arrived,
  the WebSocket close code and reason, and the cause in words (dead link,
  TCP closed without a WebSocket close, reset)

Power is not part of Sendspin, and the speaker handles standby itself (V44
never reports its power state,
[details](../docs/HARDWARE.md#power-actions-on-v44)). The Home Assistant
integration offers optional **Wake** and **Standby now** buttons, but no
power control on its media player.

Wake before play (on by default since 2026-12-27; `--no-wake-before-play`
turns it off) sends Wake (`0x0233`) over
the speaker control port before forwarding a local Play. For starts from
Music Assistant, the earliest opportunity is playback activation on the
admitted player connection. A local Wake covers the next activation for
five seconds. A held output, including a local pause, skips Wake.
V44 has no power readback, so an idle player also sends Wake when the
speaker is already awake. A failed write is logged and Play proceeds.
`--no-speaker` disables the feature.

After a successful Wake the player buffers incoming audio but waits until
400 ms after the request to claim the output. This overlaps the existing
lead time and leaves the server timestamps unchanged. All controller
Pause commands still reach the normal handler. The 1,250 ms idle lead
relies on it.

Not yet, from a spec and Music Assistant audit (2026-12-23):

- **Pairing** (the pairing PSK method is a client MUST) and re-handshake
- **Volume curve**: Music Assistant ducks the music under an announcement
  assuming amplitude = (volume / 100)^1.5; the volume goes to the speaker's
  own 0–100 scale unchanged, whose curve is not measured yet
- **The speaker's own delay** after the ALSA output (DSP and the Kleernet
  partner), for sync with other Sendspin speakers
- **Address changes**: the mDNS record keeps the address from startup
- Start at boot

### Measuring playback startup

Run `supervise sendspin --trace-start` on the LS9 and save its stdout.
This keeps the normal scheduling and buffer settings. For a supervised
trial, `--trace-controls` also accepts `play`, `pause` and `lead 1750` lines
on stdin. It opens no network control port. The optional `startup_cmd` timestamp measures
when the player queued the command for its server. Restarting the process
can leave the Music Assistant queue stopped even after it reconnects.

Set the lead only on a synced, idle player. Wait for `startup_lead` with
`accepted=true` before Play. The trial accepts 250–2,000 ms with the
standard settings. The running lead stays at 250 ms and a new connection
starts with the configured idle lead. Check `chunk due_us` and `pcm out_us`
to verify the actual schedule. A positive acknowledgment only records the
local request.

On the USB host, use the same instrumented executable as a separate
clock responder over an existing SSH connection. For example, with SSH
alias `a100` and a temporary binary at `/tmp/ls9-player`:

```sh
python3.15 tools/playback_timing.py capture /dev/cu.usbserial-DEVICE \
  --seconds 90 --clock ssh -T a100 /tmp/ls9-player clock > /tmp/usb.log
python3.15 tools/playback_timing.py report /tmp/player.log /tmp/usb.log
```

Run the commands from the repository root. Start playback after the first
`sync` line and finish before the last.
Copy the player's log to the USB host as `/tmp/player.log` before the
report step. Include the timestamped `sendspin: activated` lines to split
the request-to-stream delay at playback activation. The USB reader uses
115200 8N1, never writes to the port and records only mute, unmute,
numerical volume, standby, wake and play/pause markers. To stop early, pass
`--stop-file /tmp/done` before `--clock` and create that file to request
one last sync. Keep raw
logs outside Git. Each sync uses the shortest of seven round trips.
The report interpolates between sync points, rejects clock jumps and
reports half the largest selected round trip. USB batching, controller
logging and ALSA scheduling add uncertainty beyond this figure.

Each `startup` ID is the LS9's estimated Unix time in microseconds at
receipt of the start or full clear. Relative times use a monotonic clock.
The markers separate dispatch, focus request, playing report, PCM open,
first device write (often silence), first received chunk, first submitted
source PCM and first nonzero sample. `pcm out_us` estimates when the
first source frame leaves ALSA from the queued frames before the write.
`skipped_frames` compares the first received timestamp with the first
rendered source frame, assuming ordered contiguous PCM. A partial write
ends the trace as incomplete. A full clear starts a new timing window.

`startup_wake` records the trigger and socket write result. A
`controller_pause` marker distinguishes an incoming callback from a local
test command. For each buffer gap, `dryN` estimates when the first empty
frame leaves ALSA and `refillN` records the next source frame, if any.
Compare the chunk counts at `dryN` and `ended` to identify a final drain.
The existing underrun counter includes these drains.

Compare `pcm out_us` with the amplifier, DSP and radio unmute events.
A positive difference means the controller logged the event before the
estimated output. These markers cannot prove acoustic onset or that a
volume ramp has finished. Preserve the idle lead until repeated starts,
including announcements and wake from standby, show adequate margin.

#### A100 startup measurements, 2026-12-26

The temporary ARMv7 build played the existing Music Assistant queue at
volume 22, 24-bit stereo, 48 kHz, with zero output delay configured.
Each controller pause ended the stream and released the output. All
three starts therefore used the idle lead of 2,000 ms. The largest
selected half round trip was 2.51 ms.

| Elapsed time in ms | Initial play | After 3 s pause | After 1 s pause |
|---|---:|---:|---:|
| Play request → playback activation | 1,107 | 949 | 2,079 |
| Activation → stream start | 59 | 50 | 59 |
| Stream start → first chunk received | 15 | 2 | 19 |
| Stream start → output opened | 59 | 19 | 30 |
| Stream start → amplifier unmute | 552 | 514 | 525 |
| Stream start → A100 radio unmute and volume 22 | 756 | 719 | 732 |
| Stream start → estimated first source PCM | 1,983 | 1,983 | 1,987 |
| A100 radio unmute → estimated first source PCM | 1,226 | 1,264 | 1,255 |
| **Play request → estimated first source PCM** | **3,149** | **2,982** | **4,125** |

The first nonzero sample coincided with the first source frame each time.
All three traces reported zero skipped initial frames. The output was
already marked running after 20–60 ms while writing silence, well before
the radio unmuted. A rapid seek during this interval needs separate testing.

The largest variation occurred before activation. Compare the Music
Assistant queue and provider timestamps with the play request to locate
that delay. Earlier 1,500 ms starts lost first words, so the follow-up
also tested announcements and wake from standby.

#### A100 startup lead trials, 2026-12-27

The temporary player recorded 34 starts on one A100 with zero output
delay. Music Assistant used the existing queue and local Piper speech
without a chime. The requested volume was 14. USB showed 15 during
announcements and 14 afterward. The largest selected clock half round
trip was 13.15 ms. The original player was restored.

The table gives **milliseconds from final A100 radio unmute to estimated
first source PCM**. A negative margin means PCM was already leaving ALSA.
Ranges include repeats. The amplifier unmuted before the final radio
unmute. Dashes indicate untested combinations.

| Idle lead (ms) | Awake music | Awake speech | Wake then Play | Speech from standby |
|---:|---:|---:|---:|---:|
| 1,750 | 994 | 996 | 995 | 724 |
| 1,500 | 709 | 669 | 702 | 463 |
| 1,250 | 461–462 | 430 | 462 | 170–322 |
| 1,150 | – | – | – | 165 |
| 1,100 | – | – | – | −32 to 98 |
| 1,000 | 249 | 172 | 265 | – |
| 950 | – | 245 | – | – |
| 900 | 109–138 | 132–192 | 119 | – |
| 850 | 64–93 | – | – | – |

**Music from standby needs an earlier wake.** With Play alone at
2,000 ms, USB confirmed standby, a brief radio unmute with the amplifier
muted, then wake at +2,016 ms and a second unmute at +2,947 ms. PCM
preceded that final unmute by 973 ms. The initial 1,750 ms start showed
the same sequence with a 1,266 ms deficit. Its standby entry preceded
the capture. The report follows mute changes up to 1.5 s after PCM,
bounded by the next start or pause, to catch this second cycle.

Sending Wake before Play put the wake marker 1,276–1,742 ms before
stream start in all five trials. In a separate trial Wake arrived
206 ms **after** stream start. A controller Pause callback followed,
the player sent Pause at +772 ms and the stream ended before PCM.
The held output resumed on the next Play and released on pause. This
one observation does not establish what caused the callback.

**Speech sets the tighter limit.** The 1,100 ms repeat with a −32 ms
margin contained about 34.5 ms of initial silence. Its first nonzero
sample followed the radio unmute by only 2.4 ms, within measurement
uncertainty. One 1,150 ms run and all three 1,250 ms runs had positive
standby speech margins. Each of the 15 standalone announcements added
one playout underrun. The counter can increment after the final chunk
and does not locate the gap. A separate announcement over playing music
kept the same stream open. Its speech onset was not measured.

All 33 starts that reached PCM reported zero skipped initial frames,
including the 900 ms restart after a one-second pause. This cannot prove
the first word was audible. Keep the 2,000 ms default while addressing
wake ordering. **1,250 ms is a candidate for a longer trial** with early
wake. Its three music starts took 2,327–2,524 ms from Play to estimated
PCM, including Music Assistant's delay before the stream.

#### Wake before Play at 1,250 ms, 2026-12-27

We tested two temporary builds on one A100 at volume 22 and zero output
delay. Both used `supervise sendspin --wake-before-play --trace-controls`
and accepted `lead 1250` on stdin. The largest clock half round trip was
7.16 ms. The original player and queue were restored after the trial.

**Wake alone still allowed an unexpected Pause.** In the first five
starts, a local Play from standby left 501 ms of margin. Direct Play in
Music Assistant from standby sent Wake much later. USB saw it 61 ms before
stream start, the player requested the source at +1 ms and the controller
sent Pause at +581 ms. The stream ended at +607 ms before any source PCM.
[V44 replay](../docs/CONTROLLER_REQUIREMENTS.md#wake-ordering-with-the-temporary-ls9-player)
also produced Pause without a touch gesture when Play preceded Wake.
The two observations point to an overlap during wake. The replay does
not reproduce the exact hardware timing.

**With the 400 ms wait before claiming the output**, all nine starts
reached PCM with zero skipped initial frames and no controller Pause.
The table gives milliseconds from final A100 radio unmute to estimated
first source PCM. Local Play used the player's own controller command.

| Start | Runs | Margin (ms) |
|---|---:|---:|
| Music Assistant Play from standby | 3 | 141, 151, 178 |
| Music Assistant restart while awake | 1 | 111 |
| Local Play from standby | 1 | 496 |
| Local Play while awake, followed by speech over music | 1 | 517 |
| Standalone speech from standby | 2 | 164, 186 |
| Standalone speech while awake | 1 | 155 |

The local standby Play took 2,159 ms from request to estimated PCM.
The player cannot timestamp the Music Assistant button press. Across
all nine runs, estimated PCM began 1,224–1,251 ms after stream start.
The smallest margin leaves little room for a positive output delay or
slower wake. Keep the 2,000 ms idle default pending tests under load.

**The four standalone Piper clips across both builds each drained once.**
All 74 chunks of each clip arrived within 152 ms of stream start, well
before the first PCM. Each buffer ran out of source frames around 3.08 s
with no later chunks or refill. Neither of the two announcements mixed
over music opened a new stream or added a gap. These traces show no
mid-speech starvation.

The player received each standalone stream end about 10–15 ms before
the estimated end of the queued audio. The audio thread handled it later.
The `UpdatePlayerState(Stopped)` reply just before ALSA close ranged from
about 6 ms before to 7 ms after that estimate. Closing the device uses
`IOCTL_DROP`, so the logs cannot establish whether the last samples
played. Check the last nonzero frame and queued frames at close before
changing shutdown behavior. These are digital timings, without an
acoustic measurement.

#### Pause hold, 2026-12-27

A pause in Music Assistant or Home Assistant ends the stream. The player
used to release the output, so every resume was a cold start: Music
Assistant's own 0.9–2.1 s before activation, then the full idle lead.
Now it reports Paused to the focus service and keeps the claim and the
PCM open for 240 s, less than V44's five-minute inactivity standby. A
resume reuses the output and reports a 900 ms held lead. A speaker pause
keeps its separate 600 s hold. Music Assistant removes the playback
activity before it ends the stream; the held state is kept through that
and reported when playback returns.

V44 re-runs its unmute after Paused → Playing. One A100, volume 20–37,
zero output delay, `--trace-start` with the USB timing tool:

| Run | Lead from Music Assistant | A100 radio unmute after resume | Estimated first PCM | Margin |
|---|---:|---:|---:|---:|
| Held resumes at the 1,250 ms lead (4, pauses of 2–17 s) | 1,222–1,231 ms | 539–552 ms (704 ms once, V44 in standby) | 1,225–1,230 ms | 523–692 ms |
| Held resumes at the 900 ms lead (2, pauses of about 30 and 60 s) | 870–880 ms | 538 ms | 883–884 ms | 345–346 ms |

All runs had zero skipped initial frames. In one first-trial pause V44
entered standby about 9 s after the pause although the output was held.
Wake before play woke it 222 ms before the stream started. These are
digital timings without an acoustic measurement.

### Announcements (TTS)

Music Assistant mixes an announcement into the running Sendspin stream:
it lowers the music, sends the clip on top with a timed `stream/clear`, and
brings the music back without stopping, as on every Sendspin speaker.

- **To the Music Assistant player**: mixed over the music as above.
- **To the Home Assistant integration's media player**: Home Assistant's
  `tts.speak` marks the call as an announcement. Whenever the speaker's
  Sendspin player is available, the integration hands it to that player in
  Music Assistant (found by manufacturer Revox, a STUDIOART model and the
  speaker's name): with its chime and announcement volume, mixed in while
  music plays. Otherwise the speaker plays the URL itself (Libre source 17,
  no chime, the current volume).
- Send it to one of the two, not both (an area or device target reaches
  both): both paths then compete for the single output.

**Takeovers** (`src/luci.rs`): the speaker reports its current source
(LUCI ops `0x0A`, `0x32`) and `Play Status` (op `0x33`: 0 playing, 1
stopped, 2 paused) on port 7777. When AirPlay or a URL interrupts music,
the player asks Music Assistant to pause. If the server cannot accept
`pause`, the player leaves the group. If the other source stops or frees
the output within 2 minutes, the player requests `play` on the same
connection. A longer takeover or a pause of the other source leaves the
queue paused. Music already paused on the speaker stays paused.
The URL player keeps the output after its clip ends and only
reports stopped. On the A100 a 2.7 s TTS clip from the URL player paused
the music for 3.5 s: pause sent 3 ms after the takeover, `play` as the
clip ended, the stream back 0.8 s later.

### Music Assistant shows two players

Music Assistant lists the speaker twice: its AirPlay player and a
separate player for this Sendspin client. This is how Music Assistant
works, not something the client can fix:

- A Music Assistant player has one Sendspin output. Music Assistant's
  AirPlay provider fills it for every AirPlay device with its own
  Sendspin bridge (a server-side client that feeds AirPlay). The bridge
  can be switched off under the player's output protocols but not
  removed, and its stored record still counts as the player's Sendspin
  output.
- A protocol that rides on another, like the bridge, waits while the
  player already has a Sendspin output. A native client does not wait: it
  becomes a player of its own. Only the Cast provider adopts a client that
  connected by itself; AirPlay does not.
- AirPlay is found and bridged right after Music Assistant starts, so the
  bridge is attached before this client connects.

Matching identifiers (name, Ethernet MAC) are therefore not enough to
merge the two. Use the Sendspin player for Music Assistant (native volume
and mute); phones keep using AirPlay on the speaker directly. A native
client taking over the bridge of the same device would need a change in
Music Assistant.

In Music Assistant, an unapproved Sendspin player counts as needing
setup and offers no controls. Once approved, it offers volume and mute,
which set the speaker's own volume for every source.

### First runs (2026-12-23)

`supervise sendspin --state /tmp/ls9-sendspin` on the chief A100:

| What | Result |
|---|---|
| Discovery and handshake | Music Assistant connected 0.1 s after start: Noise handshake, hellos, `player@v1` activated, playback held back until approval. The identity was created through `getrandom`'s `/dev/urandom` fallback on Linux 3.8 |
| Playback | After approval, `stream/start` with 24-bit PCM, output claimed in 20 ms, first audio after Music Assistant's 1.4 s lead. About 10 s buffered, no late chunks, no snaps |
| Speaker controls | Touch Pause/Resume and volume callbacks arrived during playback |
| Sync correction | First build: about 100 dropped and 85 repeated frames per 10 s, the repeats from noise in the ALSA delay readings. With the 200 ms average: about 11 drops and almost no repeats per 10 s after the first 10 s, tracking about 23 ppm of drift |
| Long run | 19 minutes until the stream ended normally (`stream/end`): no snaps, no late chunks, 10 s buffered throughout, 1,741 dropped and 152 repeated frames (about 15 drops per 10 s) |
| Process | 5 threads, VmRSS 328 kB idle; binary 563,736 bytes |
| Reconnects | A clean stop (SIGTERM) said goodbye and Music Assistant reconnected 0.1 s after the restart, still approved |

**Native volume and mute (2026-12-23).** With a new key in `/lsync`, the
player sent its name and MAC address. After the operator approved it,
Music Assistant declared `playback`; its volume slider sent 10, 8, 10, 28,
24 and 22, each set on the speaker and confirmed by the speaker's push
about 0.1 s later. Mute set 0 and unmute restored 22. The key was reused
after a restart. The Sendspin protocol that first appeared on the
speaker's AirPlay player was Music Assistant's AirPlay bridge, not this
client, which stayed a player of its own (see
[Music Assistant shows two players](#music-assistant-shows-two-players)).
Reporting the Ethernet MAC instead of the Wi-Fi MAC did not change that.

Two fixes came out of these runs: a plain HTTP request to port 8928 had
replaced the live session, so a connection now replaces it only after a
successful WebSocket upgrade; and the correction now acts on the averaged
error. Once, after 7.5 minutes, Music Assistant closed the connection with
no error before it; the player stopped and released cleanly. The cause is
not known yet; the session end is now logged with its cause.

### Timing and controller runs (2026-12-23)

Office Wi-Fi, Music Assistant streaming 24-bit PCM (2.3 Mbit/s, 40
chunks/s, about 10 s ahead):

| What | Result |
|---|---|
| Arrival delay, steady state | p50 5–6 ms, p99 15–30 ms, short spikes to 50–110 ms (one of 290 ms); time-sync round trip 2.5–4 ms, clock error falling to ±0.11 ms |
| Start-up burst | Up to 700 ms of delay while the buffer fills after a start. The first build counted it and raised `min_buffer` to 760 ms; burst chunks now give no sample |
| `min_buffer_ms` | 300 → 170 ms (160 ms in a later session) once 30 s of steady samples were in; spikes inside the ±20 % band changed nothing |
| Long run | 12.5 minutes, 30,180 chunks: no underrun, no late chunk, no snap, no disconnect; about 27 ppm of drift corrected by dropping a frame every 0.8 s |
| Skip and seek | Restarted on the running output with 232 and 218 ms of lead (1.46 s before the running lead time) |
| Touch Pause/Resume | Without the controller role: silent in sync, but Music Assistant kept showing playing. With it: `pause` reached Music Assistant 14 ms after the touch, the claim was held, Resume sent `play`, and the stream restarted 0.9 s later |
| Stop on the speaker | Without the controller role the server kept streaming into silence (fixed by leaving the group). With it: `stop` sent 2 ms after the touch |

## AirPlay 2

`ls9-player airplay2` (build feature `airplay2`, off by default) is an
AirPlay 2 receiver for iPhones, Macs and Music Assistant. It runs the
vendored [shairplay](shairplay/NOTICE.md) library (LGPL-3.0, with
FairPlay, which iPhones require) with timed delivery
([design](../docs/LS9_SOURCES.md#timed-delivery-design-2026-12-27)):

- The server listens on port 7100; the stock `airplay_v2` keeps 7000 and
  the speaker's plain name, so this receiver appears as a second device
  ("<name> (ls9-player)") with its own device ID. The player's mDNS
  responder publishes its `_airplay._tcp` and `_raop._tcp` records.
- shairplay follows the sender's PTP clock (iPhones count from boot, Music
  Assistant uses Unix time) and hands over each decoded frame with its RTP
  timestamp and the sender's anchor. Each frame gets its local play time
  from them and goes into the shared playout, which corrects drift as for
  Sendspin. Realtime streams (iPhone) arrive about 1.75 s ahead, buffered
  ones (Music Assistant) about 1 s; lost realtime packets are requested
  again.
- The first decoded realtime frame can wake the speaker while the player
  waits for the sender's timing. The player claims the output only when it
  has timed audio and the 400 ms wake interval has elapsed.
  A pause during startup cancels the claim. If audio returns within
  three seconds of a successful wake, only the remaining wait applies.
  A pause during playback holds the claim (240 s by default). A stream
  teardown releases it but allows the sender to keep the AirPlay connection
  for the next stream. If another renderer takes the output, playback
  stops until the sender pauses or starts again.
- The sender's volume (dB) moves the speaker's volume: −30 dB to 0 dB maps
  linearly onto 0–100, mute to 0.
- The speaker's controls reach the sender over DACP: the sender's control
  server comes from its RTSP headers and an mDNS SRV lookup, and the
  speaker's pause, resume, next, previous and volume changes go there.
  A pause on the speaker stays until the speaker resumes, or until the
  sender confirms it and then resumes from the phone. A stop on the
  speaker ends this stream for the receiver. Volume changes in quick
  succession go to the sender as the newest value only. Tested with an
  iPhone and Music Assistant (before the 2027-01-01 hardening).
- A sender that disappears without a teardown (out of Wi-Fi range) is
  detected when its audio has drained and nothing arrived for 10 s; the
  output is then released. AirPlay 1 requests are refused: this receiver
  plays AirPlay 2 only.
- After an output or focus service failure the same stream is ignored
  until the sender pauses or starts again. A speaker name too long for
  the suffix is shortened.
- It advertises model `RevoxA100` and manufacturer `Revox`. The receiver
  checks the A100's MFi coprocessor on startup.

### MFi authentication

The experimental receiver reads the protocol version and certificate
from the A100's coprocessor on `/dev/i2c-0`, address `0x10`. Only a
successful read enables the MFi profile in discovery and `/info`. The
chip signs each sender's exchange. Its private key stays on the chip.
Use `supervise airplay2 --no-mfi` to skip I²C entirely and use the plain
speaker profile. This is separate from `--no-speaker`, which disables
the Revox control connection.

For a live check, look for the protocol version and certificate length
at startup, then `MFi response ready` when connecting an iPhone. The
latter records local response preparation. Confirm that the sender
continues to stream and the player claims the output. The icon alone
cannot establish that authentication succeeded.

The `airplay2: input` line reports the transport, codec, sample rate and
channel count selected by the receiver before conversion. The `stream`
line describes decoded output. A sender can transcode a track, so the
AirPlay codec alone cannot identify the original recording's format.

If the initial probe fails, the receiver starts with the plain profile.
If the chip fails while signing, the receiver returns an error to that
sender. It keeps the advertised profile until restart. The player
serializes chip access within its own process. Avoid starting a second
session on the stock receiver during the same authentication exchange.

## Crash recovery and restarts

Run each receiver under its own supervisor with `ls9-player supervise
sendspin` or `ls9-player supervise airplay2`. Stop the **supervisor**
with SIGTERM. It forwards the signal to a running child and cancels any
pending restart. A clean exit, a usage error (exit 2), or an intentional
stop ends supervision. One-shot commands such as `tone` and `play` never
repeat.

After an unexpected receiver exit, the supervisor retries with the same
arguments after 1, 2, 4 and 8 seconds. Five minutes of continuous child
runtime resets that budget. If the fifth short run fails, the supervisor
logs `restart limit reached` and exits with failure. Check the preceding
error, correct the cause and start the supervisor again. A restart makes
the receiver available again. The sender controls playback and reconnects.

If a child dies while holding the output, cleanup waits 250 ms for Libre
to release focus. It must reserve the local owner lock without asking for
a handoff and then confirm that ALSA is closed before clearing the stale
source. This protects the other receiver between its claim and opening
the audio device. Stock services do not take this lock.

## Switching receivers

Run both supervised commands from the same updated build. A pause keeps
the output ready for resume until the other receiver needs it. On a
Music Assistant transfer the old receiver releases the output before the
new one claims it, even if the old AirPlay connection stays open. The
lock files in `/tmp/ls9-output` can stay there across restarts.
AirPlay waits for the old receiver to release its controls before waking
the speaker. A persistently late start with no playable audio can trigger
a one-time local delay. Look for `late startup` and `first audio` in the
AirPlay log. A recovered stream can lag behind other speakers or video.
Each run reports the first block's margin and the total decoded frames
skipped before playback. Divide `startup_skipped_frames` by 48 to get
milliseconds. See [measuring AirPlay startup](../docs/LS9_SOURCES.md#measuring-airplay-startup)
and the [handoff test procedure](../docs/LS9_SOURCES.md#switching-between-airplay-and-sendspin).

## Rules the state machine keeps

1. Ask for the output first (`PlayMySource`, source 31 by default). Never
   open the output after a denial.
2. Report playing (`UpdatePlayerState(0)`) before audio, so the V44
   controller unmutes.
3. On stop, an output error, a disconnect or when the player is dropped:
   close the output and release the claim (`DisconnectMySource`), each
   exactly once. When the service takes the output away (listener
   callback 1, for example AirPlay), close the output and confirm with
   `NotifyPlaybackStopped` instead, as ssclient does. Repeated stop events
   do nothing.
4. Record volume callbacks but keep writing full-scale audio. V44 applies
   the volume in the DSP.

## Tests on the build host

```sh
cargo test
cargo test --features airplay2
cargo test -p shairplay
cargo run -- selftest
```

The commands that need the speaker refuse to run elsewhere.

## ARMv7 build for the LS9

```sh
./build-armv7.sh            # Sendspin
./build-armv7.sh airplay2   # Sendspin and AirPlay 2
```

It builds in an emulated `linux/arm/v7` Alpine 3.25 container with
Alpine's Rust 1.100 (the crate's `rust-version`, edition 2024), runs
clippy, the tests, `selftest` and `probe` there, checks that `tone`,
`supervise tone` and `play` fail cleanly without `/dev/binder`, and copies
the binary to `ls9-player-armv7`. `.cargo/config.toml` makes Cargo pick
dependency versions that build with that Rust, and `Cargo.lock` is
committed. The binary is a static, non-PIE musl executable (ARMv7, EABI5,
hard-float, about 600 KB with Sendspin, 1.9 MB with AirPlay 2 too):

- static musl avoids the LS9's glibc 2.27 and its library set
- non-PIE: QEMU's user-mode emulation crashed the static-PIE test binary
  that Alpine builds by default
- Rust's standard library supports the LS9's Linux 3.8.13 kernel (minimum
  3.2)
- but its timed waits (`recv_timeout`, `Condvar::wait_timeout`) return at
  once on that kernel and spin until the deadline; use
  `time::recv_timeout`, which sleeps between checks (`probe` reports both
  as `timed_wait_cpu_ms` and `poll_wait_cpu_ms`)

The probe values from the container describe the emulator, not the
speaker.

## Next

1. Longer Sendspin sessions: find why Music Assistant closed the
   connection once; measure the output delay through the controller and the
   Kleernet partner against another Sendspin speaker.
2. Start at boot, after backups and with rollback
   (docs/LS9_USERSPACE.md).
