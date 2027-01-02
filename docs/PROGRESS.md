# Progress

Short status of the project. Update it with each research PR.
Last updated 2027-01-02.

**Goal** — keep the Revox STUDIOART A100 usable with maintainable,
open-source software. Start with a [temporary player on stock LS9 Linux](LS9_USERSPACE.md).
Keep V44, the DSP, Kleernet and the existing streaming services in place.
Prove independent recovery before testing a replacement root filesystem.

| Area | Status | Where |
|---|---|---|
| Home Assistant integration | ✅ Released (v0.20.2) | [README](../README.md) |
| Network protocol (ports 50007, 7777) | ✅ Mostly mapped | [PROTOCOL.md](PROTOCOL.md) |
| LS9 audio player | 🟡 C client played on both A100s and yielded to AirPlay. Rust player with Binder transport, ALSA output and a `tone` command. Ran on the chief A100 from `/tmp`: granted, tone heard on both speakers, touch pause/resume and volume callbacks work, hands over to AirPlay, released cleanly. A supervisor clears the controller's stale source after a crash. Plays local 48 kHz WAV clips, left/right correct on the pair. **Sendspin player plays Music Assistant's stream** (own mDNS, Noise-encrypted 1.0.0-rc2, timed PCM) with native volume and mute; Music Assistant keeps it as a player of its own next to the AirPlay one, whose single Sendspin slot its AirPlay bridge holds; power stays with the speaker (the controller never reports it); measures its network timing and adapts `min_buffer_ms` (170 ms on the office Wi-Fi instead of 300), keeps a settable output delay, detects dead connections, and sends the speaker's own pause, resume, next, previous and stop to Music Assistant's queue (controller role), admits server connections by the spec's multiple-server rules (a probe no longer disconnects Music Assistant), and passes Music Assistant's mixed-in announcements. **AirPlay 2 receiver** (opt-in `airplay2`) plays iPhone and Music Assistant streams on the sender's timeline, with the speaker's controls and volume going back to the sender; pairing and measuring the speaker's own output delay pending | [ls9-player](../ls9-player/README.md) · [First implementation](LS9_USERSPACE.md#first-implementation) |
| LS9 backup | 🟡 Original nine files matched the speaker. Added verified boot B, rootfs and firmware status copies. Two live YAFFS2 partition copies missing, August environment copies stale | [Inventory](LS9_USERSPACE.md#backup-inventory) |
| LS9 recovery | 🟡 V44 USB readback tested. Rear button risks factory reset. Direct LS9 boot connection and independent restore unverified | [Board evidence](HARDWARE.md#a100-usb-boot-evidence) · [Rear button](HARDWARE.md#a100-rear-button) · [USB checks](LS9_BT_ROLLBACK.md#recovery-from-the-rear-service-usb) · [Recovery checklist](LS9_USERSPACE.md#before-any-flash-trial) |
| LS9 ↔ controller link | ✅ Reconstructed, partly verified live. Normal SET acknowledgement path traced in build 3957 | [UART replies](HARDWARE.md#traffic-observed-on-the-link) |
| Controller hardware and pins | 🟡 From firmware, board not checked | [HARDWARE.md](HARDWARE.md#controller-firmware-image) |
| Controller boot, power, timers | ✅ Reconstructed | [A100_BOOT.md](A100_BOOT.md) |
| Controller settings and presets | ✅ Reconstructed | [A100_SETTINGS.md](A100_SETTINGS.md) |
| A100 DSP (programs, map, dynamics) | ✅ Reconstructed | [HARDWARE.md](HARDWARE.md#a100-dsp-chip-and-programs) |
| Kleernet radio (commands, pairing, storage) | 🟡 V44 pairing, presence, shared three-second retry and periodic B100 sync traced. Radio tick period unmeasured | [D83_RADIO.md](D83_RADIO.md#delayed-subwoofer-information) |
| B100 subwoofer | ✅ Decoded, simulator | [HARDWARE.md](HARDWARE.md#b100-firmware-v15) |
| Controller emulator | 🟡 V44 recovers both partners after restart with delayed B100 replies. Also covers independent outages, DSP switching, pairing timeout, lost ACKs, touch playback and standby | [Dual restart](CONTROLLER_REQUIREMENTS.md#delayed-b100-replies-after-restart) · [Dual partners](CONTROLLER_REQUIREMENTS.md#dual-partner-replay) · [Link recovery](CONTROLLER_REQUIREMENTS.md#link-loss-and-recovery) · [Retries](CONTROLLER_REQUIREMENTS.md#automatic-radio-and-lost-acknowledgements) · [Playback and standby](CONTROLLER_REQUIREMENTS.md#playback-and-standby-replay) |
| Replacement controller requirements | 🟡 First version | [CONTROLLER_REQUIREMENTS.md](CONTROLLER_REQUIREMENTS.md) |
| Controller recovery (SWD or bootloader) | ⛔ Not started, needs the board | [Controller safety](CONTROLLER_REQUIREMENTS.md#safety) |
| Replacement controller firmware | ⬜ Deferred. V44 remains the hardware controller | — |

## Playback review (2026-12-26)

The owner reports several days of stable use. Offline regression tests
now cover paused takeovers, server replacement, loss of the player role,
the first audio frame after a timed announcement cut and errors during
focus handling. The startup trial covered playback and controller pauses.
Touch pause followed by AirPlay and reconnect while paused remain untested
on the speaker.

## Playback timing (2026-12-26 and 2026-12-27)

[Three live starts with aligned LS9 and USB logs](../ls9-player/README.md#measuring-playback-startup)
showed zero skipped initial frames. Play to activation varied from 949 to
2,079 ms. Output followed the A100 radio unmute by an estimated 1,226 to
1,264 ms. The original binary was restored after the trial.

The [34-start lead trial](../ls9-player/README.md#a100-startup-lead-trials-2026-12-27)
found a separate wake delay. Play alone from confirmed standby put PCM
973 ms ahead of the final radio unmute even at the 2,000 ms default.
All five Wake-before-Play trials had positive margins. A Wake sent after
stream start coincided with a controller Pause before PCM. The next Play
resumed cleanly. At 1,250 ms, the three standby speech runs had 170–322 ms
of margin. At 1,100 ms one repeat missed by 32 ms. Keep 1,250 ms
experimental. The original player and default lead were restored.

The [wake-before-play follow-up](../ls9-player/README.md#wake-before-play-at-1250-ms-2026-12-27)
reproduced an unexpected controller Pause on direct Music Assistant Play
from standby. [V44 replay](CONTROLLER_REQUIREMENTS.md#wake-ordering-with-the-temporary-ls9-player)
also produced Pause without a touch gesture. The optional
`--wake-before-play` now buffers audio while giving V44 400 ms from Wake
before requesting the output. At 1,250 ms, all nine revised starts had
zero skipped initial frames and 111–517 ms of estimated margin after
radio unmute. The four standalone speech clips across both builds each
drained once after the final chunk. No mid-speech refill occurred.
The original player resumed the queue at volume 22 with its 2,000 ms lead.

## Receiver supervision (2026-12-29)

[Crash recovery and restarts](../ls9-player/README.md#crash-recovery-and-restarts)
now reserve the local output before checking ALSA and bound retries per
receiver. All ten supervisor tests passed on the A100. The race test
used real file locks with simulated focus and PCM state. It reproduced
the old unwanted stop on the host before the fix.

On the speaker, an isolated Sendspin instance with an unusable state
directory retried after 1, 2, 4 and 8 seconds, then stopped at 15.273 s.
A usage error exited once. Stopping an isolated AirPlay supervisor during
its second delay cancelled the next launch. In a separate live trial,
SIGKILL of the idle Sendspin child led to a new child 1.001 s after exit
detection. Music Assistant reconnected 2.021 s into that run. Stopping
the supervisor shut the child down cleanly. The previous build was
restored. No active playback crash or simultaneous live takeover was
induced.

## Bluetooth (2026-12-30)

The [stock A100 negotiation](LS9_SOURCES.md#stock-a100-bluetooth-negotiation-2026-12-30)
exposed one SBC sink. The iPhone streamed at 328 kb/s. The firmware
contains AAC code, but the active endpoint registration stops after
SBC. The [independent receiver](LS9_SOURCES.md#independent-bluetooth-receiver)
now decodes SBC and [AAC-LC](LS9_SOURCES.md#aac-lc-negotiation-and-decoding)
media payloads offline and feeds 44.1 or 48 kHz
input into the player's 48 kHz stereo queue. Reference comparisons and
ARMv7 emulation passed. Live reception still uses stock Bluetooth.
The [live ownership trial](LS9_SOURCES.md#live-ownership-and-automatic-recovery)
claimed and released the A100's HCI user channel. Stock Bluetooth returned
with the same adapter identity and pairing file. An [unexpected reboot](LS9_SOURCES.md#reconnect-and-unexpected-restart)
preceded successful iPhone reconnection and playback. A [restart without
claiming Bluetooth](LS9_SOURCES.md#restart-without-claiming-bluetooth)
also lost port 50007. The kernel killed `luci_service` under memory
pressure around seven minutes later and the LS9 restarted (the cause of
this first reset was not captured; the repeat captured the controller's
`Libre rst`).
The [LUCI replay](LS9_SOURCES.md#luci-listener-and-queue-lifetime) reproduced
queue growth during a stalled callback and a stale entry after failed
death registration. The queue drained on resume. A healthy stock process
still had peak RSS of 2,912 KiB after more than 11 hours.
An [offline replay](LS9_SOURCES.md#keeping-shared-controls-available) retained
the shared LUCI and AUX registrations with stock Bluetooth disabled.
The [instrumented repeat](LS9_SOURCES.md#instrumented-restart-and-ble-control-channel-2026-12-31)
on 2026-12-31 isolated the busy thread to BLE control. LUCI anonymous
memory grew by 1.79 MiB/s. USB captured the controller's `Libre rst`
recovery path. Keep the stock handler running until the local BLE peer
and controller tunnel can survive an audio handover.

The [exclusive mode](LS9_SOURCES.md#exclusive-bluetooth-startup) has a
read-only preflight and a separate one-shot HCI probe. Offline tests
exercise SBC negotiation, media channel setup, fragmented RTP audio,
loss recovery and suspend/resume. Live phone connections still use
stock Bluetooth. The proposed persistent switch from 3 to 0 has not
been made. The [rollback rehearsal](LS9_BT_ROLLBACK.md) confirmed the
factory file and live mode agree on 3. The player reads mode over
loopback LUCI to avoid the crashing shell client. In the 2026-12-31
baseline, all 91 stock health
checks passed over 15 min 32 s. An independent restore path remains
unverified.

The [single-phone host](LS9_SOURCES.md#single-phone-bluetooth-host-2026-12-31)
now handles incoming ACL links, non-bonding Numeric Comparison, L2CAP,
SDP and AVRCP in a packet replay. A simulated phone can deliver SBC or AAC
through both transport layers to stereo PCM. The opt-in
[interactive receiver](LS9_SOURCES.md#interactive-bluetooth-receiver)
adds controller initialization, the HCI event loop, explicit terminal
confirmation and source 31 audio focus. All 34 simulated Bluetooth tests
passed on the LS9 CPU, including recovery after a 350 ms media pause.
The [RAM-only SBC replay](LS9_SOURCES.md#sustained-sbc-replay) processed
27.31 s of 44.1 kHz audio in 1.93 s and 25.09 s of 48 kHz audio in
0.93 s. The receiver refused stock mode on the A100.
With the [AAC endpoint](LS9_SOURCES.md#sustained-aac-replay), 41 regular
Bluetooth tests and both sustained replays passed in RAM on the A100.
Six AAC runs at both rates had no simulated underruns. At 44.1 kHz the
slowest access unit took 18.77 ms in a fresh process and 5.83 ms after
warmup. The phone's codec selection still needs a live trial.
Real pairing and speaker playback through this receiver remain unverified.

The [RAM-only iPhone investigation](LS9_SOURCES.md#ram-only-iphone-trial-on-p3957)
found only one controller. The offline firmware replay distinguishes
playback control, GATT cleanup and the persistent switch. None supplied
a verified live radio handover. The historical restart tool now refuses
live restart actions. The normal source-switch callback disconnects the
A2DP profile. During a live iPhone switch from stock Bluetooth to stock
AirPlay, all 9,349 controller samples showed the radio up and running
with the same HCI worker. Both stages were audible. No window for
exclusive ownership was observed. [Controller lifecycle replays](LS9_SOURCES.md#controller-lifecycle-and-local-ble-continuity)
show the local BLE worker can read with the adapter marked off. Normal
shutdown and failed startup both request a Bluetooth configuration save.
The [independent Rust host](LS9_SOURCES.md#exclusive-bluetooth-startup)
uses the kernel HCI user channel. Thirteen controller and runtime tests
passed in RAM on the A100 with simulated HCI and PCM, including two
initialization and release cycles without discovery. The control monitor
checks socket continuity and, for a future cold boot, absence of the stock
HCI worker. The [rollback verifier](LS9_BT_ROLLBACK.md#verify-the-three-boots)
passed the live stock rehearsal and rejected a second stage on the same
boot. Disabled and restored boots were simulated. Verify independent
rollback before changing the setting. Physical radio reacquisition by
the Rust host remains untested.

The [startup supervisor](LS9_BT_ROLLBACK.md#startup-supervisor-rehearsal)
verified stock mode in 1,007 ms on three RAM-only runs on a running unit
(not at boot) and preserved
the modeled two-second delay. A simulated hang timed out in 2,506 ms.
Use a foreground check because the LS9 shell lost a completed job's
status across a sleep. SSH launched the rehearsals on a running A100.
The stock watchdog is disabled. Unattended cold start and persistent
restore remain unproven. The setter was tested only with a simulated store.

The [offline LS9 boot replay](LS9_BT_ROLLBACK.md#offline-ls9-boot-replay)
ran the p3957 init parser and dispatcher through 100 commands. Both
healthy trials reached the handler's Bluetooth setup after the supervisor
returned. Five fault cases held the modeled launcher. The independent
boot-complete marker still appeared. No live boot was attempted.

The [automatic restore replay](LS9_BT_ROLLBACK.md#automatic-restoration-in-the-emulator)
restored `BT_CONTROLLER` from 0 to 3 in memory and resumed the stock
launch sequence after verified readback of an in-memory store, even with
a lost write reply.
Six failure cases held startup. Both native and ARMv7 supervisors passed.
A second simulated boot never repeated the write. Independent launch
and durable recovery on hardware remain open.

The [launcher failure tests](LS9_BT_ROLLBACK.md#what-survives-a-launcher-failure)
showed that p3957 init leaves the one-shot launcher stopped after both
success and failure. Local verification and simulated restoration
worked with LUCI absent and no SSH launch. The shell rehearsal now
rejects an empty checker even when the LS9 shell returns zero.
Five RAM-only checks passed on the running A100 via SSH.

The [diskless ARM boot rehearsal](LS9_USERSPACE.md#diskless-arm-boot-and-recovery-rehearsal)
passed eight cases. An external QEMU monitor booted a minimal recovery
image after all seven failures, including a panic after the success
message. The virtual board has no speaker storage. On the A100, the
live partition map and read-only checksums of both boot slots, the
shared root and firmware status matched the backups. The updater
contains only a prefix of slot A and no separate slot B payload.
There is no verified independent monitor on the speaker.

## Review (2027-01-01)

All Rust builds (default, AirPlay, Bluetooth, none, all features) passed
clippy and their tests on the host and under ARMv7 emulation; all 384
Python tests passed locally with the firmware replays (CI runs 88 of the
LS9 ones; the replays need `unicorn` and `fw/`). A code review fixed:

- AirPlay: a phone resuming after confirming a speaker pause stayed silent
  for up to 240 s; a speaker stop or an expired hold let the same stream
  reclaim the output; a sender leaving without a teardown kept the output
  claimed; an empty UDP datagram ended a realtime stream and any host
  could inject sync packets; replaced buffered streams kept decoding; an
  older session's end could release a newer stream; volume bursts queued
  DACP requests; AirPlay 1 connected but stayed silent (now refused).
- Bluetooth: the cleanup reset failed after a close started by the
  speaker; media after a local close counted as a failure; AVRCP rejected
  a reserved volume bit.
- Tools: error messages could print the speaker's address or the USB
  adapter's serial number; `host_link_log` trusted unknown SSH host keys.

The firmware re-check confirmed the MFi register sequence and handshake,
the SBC-only stock endpoint and the LUCI BLE leak (no `free` after a
zero-length `recv`, then a busy loop). It found that `BT_CONTROLLER=0`
also skips loading the Bluetooth driver, so the planned 3→0 trial needs
the player to load `bt8xxx` itself
([mode table](LS9_SOURCES.md#bluetooth-controller-ownership-2026-12-30)).
Several summaries above were reworded where they overstated emulator or
running-unit results.

## Firmware re-check (2027-01-02)

- Mode 0 keeps the local BLE peer: stock code connects it before reading
  `BT_CONTROLLER`. The `disabled` check expected no peer and now requires
  one stable peer ([details](LS9_SOURCES.md#keeping-shared-controls-available)).
- `LibreEnv` ignores a failed flash write, so a same-boot readback proves
  only its RAM copy ([evidence](LS9_BT_ROLLBACK.md#firmware-evidence-and-remaining-work)).
- `mtd11` holds the [stock updater](HARDWARE.md#stock-update-path-bsl),
  which installs staged images and offers no independent recovery.
- The live kernel command line and initrd size differ from the stored
  ones, so the plain initrd and header are unlikely to be a usable hook.
- `airplay_v2` opens ALSA directly; Spotify uses `AudioTrack`.
- `revox_cli.py` now requires `--force` for known reset, update, network
  and access commands and for more critical NV items
  ([CLI](PROTOCOL.md#the-cli--poke-the-speaker-without-home-assistant)).

## Next steps

1. The defaults are now a 1,250 ms idle lead with wake before play, and a
   240 s pause hold with a 900 ms held lead
   ([pause hold](../ls9-player/README.md#pause-hold-2026-12-27)). Repeat
   starts under load, with a positive output delay and with rapid seeks. Check whether
   the last nonzero speech frame leaves ALSA before the output closes.
   Trace the separate delay before playback activation in Music Assistant.
2. Measure the A100's own delay after the ALSA output (DSP and the
   Kleernet partner) against another Sendspin speaker and set it as the
   output delay. On the next player trial, check that a touch pause
   survives a short AirPlay takeover and that reconnecting releases the
   old claim. Save the disconnect log if Music Assistant drops again.
3. In parallel, complete the per-unit backups and verify independent LS9
   recovery. Keep one speaker as the stock reference.
4. Persistent startup and application rollback come after the backups.
5. The opt-in `airplay2` source plays iPhone and Music Assistant streams
   with timed delivery and bidirectional controls
   ([results](LS9_SOURCES.md#on-the-speaker-2026-12-28)).
   The iPhone accepted the A100's [MFi response](LS9_SOURCES.md#mfi-on-the-a100-2026-12-28)
   and streamed stereo audio. Both tracks sounded clean after the
   [timing fixes](LS9_SOURCES.md#playback-timing). In the
   [Mac browser trial](LS9_SOURCES.md#mac-browser-playback-2026-12-28)
   the Mac kept the speaker selected across a stream teardown. Five of
   six starts claimed the output in time. Verify the earlier wake for
   the sixth case on hardware, then compare lip sync and pause latency
   with the stock receiver.
6. [Switching between AirPlay and Sendspin](LS9_SOURCES.md#switching-between-airplay-and-sendspin)
   exposed a 30.91 s wait for the PCM after a successful focus grant.
   The next transfer released the output correctly but AirPlay discarded
   975 late chunks and Sendspin forwarded an unexpected Resume.
   [Wake ordering and late startup recovery](LS9_SOURCES.md#late-startup-recovery)
   are implemented. After clearing CPU load from stale maintenance
   shells, a listener confirmed both directions on the same build.
   AirPlay rendered about 69 s without a timing shift. The
   [startup diagnostics](LS9_SOURCES.md#measuring-airplay-startup)
   measured 117–174 ms of skipped PCM over four transfers before
   [guarded preparation](LS9_SOURCES.md#guarded-buffered-preparation).
   Both live retests with the guard preserved the first frame with zero
   timing shift and returned to Sendspin without an unexpected Resume.
   [Three later round trips with USB](LS9_SOURCES.md#music-assistant-transfer-gaps-with-usb)
   showed early unmute in both directions. One AirPlay deadline was
   already past at receipt, losing 707 ms. Investigate sender clock
   readiness and receiver clock freshness before shortening any lead.
7. Retest the 2027-01-01 AirPlay fixes on the speaker: speaker pause then
   resume from the phone, speaker stop, and a phone leaving Wi-Fi.
8. Bluetooth before any 3→0 trial: load `bt8xxx` from the player, keep
   the stock BLE socket open (LUCI leaks and
   spins when it closes), then try a real phone for pairing order, L2CAP
   pending responses and AVDTP close.
9. Keep independent LS9 recovery (mask-ROM USB boot, unproven) as the gate
   for every persistent change; no persistent startup hook is known yet.

A newer kernel without kexec is not possible with what is known: every
boot stage, U-Boot and the kernel included, appears encrypted (uniform
byte statistics) and carries what looks like a signing header; only the
initrd and the kernel command line are plain, and the running system uses
different values. Signature enforcement was
not observed and mask-ROM USB RAM boot is untested
([analysis](HARDWARE.md#encryption-of-the-boot-stages-2026-12-23)).

Controller research remains available for follow-up, including D83 timing,
UART captures and the effect of early sync on saved B100 settings.
