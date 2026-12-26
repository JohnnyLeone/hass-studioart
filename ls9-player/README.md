# ls9-player

A temporary audio player for the Libre LS9 module in the Revox STUDIOART
A100, following [the LS9 plan](../docs/LS9_USERSPACE.md#first-implementation):
a [Sendspin](https://www.sendspin-audio.com/) player for Music Assistant on
the stock LS9 Linux. Rust. The standard library only, except for Sendspin's
cryptography and socket options: pure-Rust crates
([`snow`](https://crates.io/crates/snow) with RustCrypto primitives,
`sha1`, `sha2`, `socket2`), no C code.

So far it contains:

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
- **crash recovery** (`src/supervisor.rs`) tracks the player's claim.
  If the player dies holding the output, the supervisor checks that ALSA
  reports `closed` before reclaiming and releasing the source. It skips
  recovery if the check fails.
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
| `sendspin [--name N] [--port P] [--state DIR] [--source S] [--no-speaker]` | LS9 only. Run a Sendspin player (see [Sendspin](#sendspin)). Defaults: the speaker's own name, port 8928, identity in `/lsync/ls9-player` (persistent; `/tmp/ls9-sendspin` where `/lsync` is missing), source 31, volume and mute through the speaker's control port. `--name` fixes the name, `--no-speaker` drops the control port. Run it under `supervise` |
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
  2000 from idle (focus claim, controller unmute, ALSA) and 250 while the
  output plays, so a seek or track jump restarts faster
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
  dropped after 30 s, and at most 4 sockets are open. Before this, any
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

Not yet, from a spec and Music Assistant audit (2026-12-23):

- **Pairing** (the pairing PSK method is a client MUST) and re-handshake
- **Volume curve**: Music Assistant ducks the music under an announcement
  assuming amplitude = (volume / 100)^1.5; the volume goes to the speaker's
  own 0–100 scale unchanged, whose curve is not measured yet
- **The speaker's own delay** after the ALSA output (DSP and the Kleernet
  partner), for sync with other Sendspin speakers
- **Address changes**: the mDNS record keeps the address from startup
- Start at boot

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

## Desktop

```sh
cargo test
cargo run -- selftest
cargo run -- probe
```

`tone` refuses to run on a desktop.

## ARMv7 build for the LS9

```sh
./build-armv7.sh
```

It builds in an emulated `linux/arm/v7` Alpine 3.25 container with
Alpine's Rust 1.100 (the crate's `rust-version`, edition 2024), runs
clippy, the tests, `selftest` and `probe` there, checks that `tone`,
`supervise tone` and `play` fail cleanly without `/dev/binder`, and copies
the binary to `ls9-player-armv7`. `.cargo/config.toml` makes Cargo pick
dependency versions that build with that Rust, and `Cargo.lock` is
committed. The binary is a static, non-PIE musl executable (ARMv7, EABI5,
hard-float, about 550 KB with Sendspin):

- static musl avoids the LS9's glibc 2.27 and its library set
- non-PIE: QEMU's user-mode emulation crashed the static-PIE test binary
  that Alpine builds by default
- Rust's standard library supports the LS9's Linux 3.8.13 kernel (minimum
  3.2)

The probe values from the container describe the emulator, not the
speaker.

## Next

1. Longer Sendspin sessions: find why Music Assistant closed the
   connection once; measure the output delay through the controller and the
   Kleernet partner against another Sendspin speaker.
2. Restart policy and start at boot, after backups and with rollback
   (docs/LS9_USERSPACE.md).
