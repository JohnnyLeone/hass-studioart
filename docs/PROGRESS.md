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
| Kleernet radio (commands, pairing, storage) | 🟡 V44 pairing, presence, shared three-second retry and periodic B100 sync traced. Radio tick period unmeasured | [D83_RADIO.md](D83_RADIO.md#delayed-subwoofer-information) |
| B100 subwoofer | ✅ Decoded, simulator | [HARDWARE.md](HARDWARE.md#b100-firmware-v15) |
| Controller emulator | 🟡 V44 recovers both partners after restart with delayed B100 replies. Also covers independent outages, DSP switching, pairing timeout, lost ACKs, touch playback and standby | [Dual restart](CONTROLLER_REQUIREMENTS.md#delayed-b100-replies-after-restart) · [Dual partners](CONTROLLER_REQUIREMENTS.md#dual-partner-replay) · [Link recovery](CONTROLLER_REQUIREMENTS.md#link-loss-and-recovery) · [Retries](CONTROLLER_REQUIREMENTS.md#automatic-radio-and-lost-acknowledgements) · [Playback and standby](CONTROLLER_REQUIREMENTS.md#playback-and-standby-replay) |
| Replacement controller requirements | 🟡 First version | [CONTROLLER_REQUIREMENTS.md](CONTROLLER_REQUIREMENTS.md) |
| Recovery path (SWD or bootloader) | ⛔ Not started, needs the board | — |
| Replacement controller firmware | ⬜ Not started | — |

## Next steps

1. Measure the D83 tick period and check LS9 reply bytes on the UART.
   Compare lost and delayed B100 reports and trace which sync changes V15 saves.
2. Open an A100 and locate the controller's SWD pads. Read out the
   bootloader without writing.
3. Start the replacement firmware skeleton against the emulator.
