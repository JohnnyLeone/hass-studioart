# Progress

Short status of the project. Update it with each research PR.
Last updated 2026-12-29.

**Goal** — keep the Revox STUDIOART A100 usable with maintainable,
open-source software. Start with a [temporary player on stock LS9 Linux](LS9_USERSPACE.md).
Keep V44, the DSP, Kleernet and the existing streaming services in place.
Prove independent recovery before testing a replacement root filesystem.

| Area | Status | Where |
|---|---|---|
| Home Assistant integration | ✅ Released (v0.20.2) | [README](../README.md) |
| Network protocol (ports 50007, 7777) | ✅ Mostly mapped | [PROTOCOL.md](PROTOCOL.md) |
| LS9 audio player | 🟡 C client played on both A100s and yielded to AirPlay. Rust player with Binder transport, ALSA output and a `tone` command. Ran on the chief A100 from `/tmp`: granted, tone heard on both speakers, touch pause/resume and volume callbacks work, hands over to AirPlay, released cleanly. A supervisor clears the controller's stale source after a crash. Plays local 48 kHz WAV clips, left/right correct on the pair. **Sendspin player plays Music Assistant's stream** (own mDNS, Noise-encrypted 1.0.0-rc2, timed PCM) with native volume and mute; Music Assistant keeps it as a player of its own next to the AirPlay one, whose single Sendspin slot its AirPlay bridge holds; power stays with the speaker (the controller never reports it); measures its network timing and adapts `min_buffer_ms` (170 ms on the office Wi-Fi instead of 300), keeps a settable output delay, detects dead connections, and sends the speaker's own pause, resume, next, previous and stop to Music Assistant's queue (controller role), admits server connections by the spec's multiple-server rules (a probe no longer disconnects Music Assistant), and passes Music Assistant's mixed-in announcements. **AirPlay 2 receiver** (opt-in `airplay2`) plays iPhone and Music Assistant streams on the sender's timeline, with the speaker's controls and volume going back to the sender; pairing and measuring the speaker's own output delay pending | [ls9-player](../ls9-player/README.md) · [First implementation](LS9_USERSPACE.md#first-implementation) |
| LS9 backup | 🟡 Nine files verified against existing checksums. Five live partition copies missing | [Inventory](LS9_USERSPACE.md#backup-inventory) |
| LS9 recovery | ⛔ Independent boot and restore unproven on A100. No verified rootfs rollback | [Recovery checklist](LS9_USERSPACE.md#before-any-flash-trial) |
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

A newer kernel without kexec is blocked for now: every boot stage, U-Boot and
the kernel included, is encrypted and carries a signing header; only the
initrd and the kernel command line are plain
([analysis](HARDWARE.md#encryption-of-the-boot-stages-2026-12-23)).

Controller research remains available for follow-up, including D83 timing,
UART captures and the effect of early sync on saved B100 settings.
