# Progress

Short status of the project. Update it with each research PR.
Last updated 2026-12-22.

**Goal:** open firmware for the Revox STUDIOART A100, starting with the
controller. The stock LS9 (AirPlay 2, Cast, Spotify Connect) stays.
The Home Assistant integration is the practical result along the way.

| Area | Status | Where |
|---|---|---|
| Home Assistant integration | ✅ Released (v0.18.0) | [README](../README.md) |
| Network protocol (ports 50007, 7777) | ✅ Mostly mapped | [PROTOCOL.md](PROTOCOL.md) |
| LS9 ↔ controller link | ✅ Reconstructed, partly verified live. Normal SET acknowledgement path traced in build 3957 | [UART replies](HARDWARE.md#traffic-observed-on-the-link) |
| Controller hardware and pins | 🟡 From firmware, board not checked | [HARDWARE.md](HARDWARE.md#controller-firmware-image) |
| Controller boot, power, timers | ✅ Reconstructed | [A100_BOOT.md](A100_BOOT.md) |
| Controller settings and presets | ✅ Reconstructed | [A100_SETTINGS.md](A100_SETTINGS.md) |
| A100 DSP (programs, map, dynamics) | ✅ Reconstructed | [HARDWARE.md](HARDWARE.md#a100-dsp-chip-and-programs) |
| Kleernet radio (commands, pairing, storage) | 🟡 Loader, pairing states and journal checksums traced. Radio timing unverified | [D83_RADIO.md](D83_RADIO.md) |
| B100 subwoofer | ✅ Decoded, simulator | [HARDWARE.md](HARDWARE.md#b100-firmware-v15) |
| Controller emulator | 🟡 Stock V44 handles partner arrival and removal, touch volume, pause, resume, track swipes, standby and wake | [Radio](CONTROLLER_REQUIREMENTS.md#radio-report-replay) · [Playback and standby](CONTROLLER_REQUIREMENTS.md#playback-and-standby-replay) |
| Replacement controller requirements | 🟡 First version | [CONTROLLER_REQUIREMENTS.md](CONTROLLER_REQUIREMENTS.md) |
| Recovery path (SWD or bootloader) | ⛔ Not started, needs the board | — |
| Replacement controller firmware | ⬜ Not started | — |

## Next steps

1. Extend radio replay to respond to pairing commands and test timeouts.
   Check LS9 reply bytes on the UART and test lost acknowledgements.
2. Open an A100 and locate the controller's SWD pads. Read out the
   bootloader without writing.
3. Start the replacement firmware skeleton against the emulator.
