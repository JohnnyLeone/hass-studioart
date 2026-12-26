# Progress

Short status of the project. Update it with each research PR.
Last updated 2026-12-26.

**Goal** — keep the Revox STUDIOART A100 usable with maintainable,
open-source software. Start with a [temporary player on stock LS9 Linux](LS9_USERSPACE.md).
Keep V44, the DSP, Kleernet and the existing streaming services in place.
Prove independent recovery before testing a replacement root filesystem.

| Area | Status | Where |
|---|---|---|
| Home Assistant integration | ✅ Released (v0.20.2) | [README](../README.md) |
| Network protocol (ports 50007, 7777) | ✅ Mostly mapped | [PROTOCOL.md](PROTOCOL.md) |
| LS9 audio player | 🟡 C client played on both A100s and yielded to AirPlay. Rust player with Binder transport, ALSA output and a `tone` command. Ran on the chief A100 from `/tmp`: granted, tone heard on both speakers, touch pause/resume and volume callbacks work, hands over to AirPlay, released cleanly. A supervisor clears the controller's stale source after a crash. Plays local 48 kHz WAV clips, left/right correct on the pair. **Sendspin player plays Music Assistant's stream** (own mDNS, Noise-encrypted 1.0.0-rc2, timed PCM) with native volume and mute; Music Assistant keeps it as a player of its own next to the AirPlay one, whose single Sendspin slot its AirPlay bridge holds; power stays with the speaker (the controller never reports it); measures its network timing and adapts `min_buffer_ms` (170 ms on the office Wi-Fi instead of 300), keeps a settable output delay, detects dead connections, and sends the speaker's own pause, resume, next, previous and stop to Music Assistant's queue (controller role), admits server connections by the spec's multiple-server rules (a probe no longer disconnects Music Assistant), and passes Music Assistant's mixed-in announcements; pairing and measuring the speaker's own output delay pending | [ls9-player](../ls9-player/README.md) · [First implementation](LS9_USERSPACE.md#first-implementation) |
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
focus handling. The updated player still needs a hardware check.

## Next steps

1. Measure the A100's own delay after the ALSA output (DSP and the
   Kleernet partner) against another Sendspin speaker and set it as the
   output delay. On the next player trial, check that a touch pause
   survives a short AirPlay takeover and that reconnecting releases the
   old claim. Save the disconnect log if Music Assistant drops again.
2. In parallel, complete the per-unit backups and verify independent LS9
   recovery. Keep one speaker as the stock reference.
3. Persistent startup and application rollback come after the backups.

A newer kernel without kexec is blocked for now: every boot stage, U-Boot and
the kernel included, is encrypted and carries a signing header; only the
initrd and the kernel command line are plain
([analysis](HARDWARE.md#encryption-of-the-boot-stages-2026-12-23)).

Controller research remains available for follow-up, including D83 timing,
UART captures and the effect of early sync on saved B100 settings.
