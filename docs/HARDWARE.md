# A100 hardware and open firmware research

Start by reproducing the network side on a computer. Keep the original speaker
controller in charge of power, battery, amplifier and radio functions until we
can verify their interfaces independently. The [wire protocol](PROTOCOL.md)
gives us a way to test an implementation against Home Assistant now.

## What we know

| Evidence | Finding | Limit |
|---|---|---|
| 110 group 2 `0x38` replies across 11 local captures | LS9 V3957, Controller V44, Kleernet V3, `mcuType=1` throughout | One observed configuration. We need separate S100 evidence. |
| Three extracted `83_IMAGE_NETWORK*` images | All report build 3957 in `system/build.prop`. The LUCI service is 32-bit ARM Linux. The modules directory is `3.8.13-mrvl`. | A common build ID does not imply identical images. |
| `system/bin/startup.sh`, `sbin/unmute_audio.sh` | Separate LUCI, device and streaming services. The audio script uses ALSA mixer controls and playback. | The scripts do not identify the speaker's DAC or amplifier. |
| A100 `/proc/mtd` snapshot | 256 MiB whole NAND device (`mv_nand`), 40 MiB rootfs, 125 MiB app, paired boot image partitions and device-specific storage | The whole device overlaps the partitions. Two boot partitions do not prove rollback works. |
| Controller status, update path and LUCI host messages | Separate Atmel controller is the working model for the port 50007 controls. | Exact MCU, board revision, serial framing and audio wiring are unconfirmed. |

The [Libre LS9-AC11DBT datasheet, pp. 13–15](https://usermanual.wiki/Libre-Wireless-Technologies/LS9-AC11DBT.User-manual-3586750.pdf#page=13)
lists digital audio over I²S or S/PDIF. It places host UART TX/RX on J1 pins
43/45 for revision 1.1 and 49/51 for revision 1.2. The Linux service contains
both `/dev/ttyS0` and `/dev/ttyS1`. Identify the actual module and board revision
before using any pin assignments. Wireshark records the network side only.

## Service USB

The connected A100 identified itself on macOS as `REVOXA100`, FTDI
`0403:6001`, with the built-in AppleUSBFTDI driver. At **115200 baud, 8N1**,
the service port printed command IDs and status messages during ordinary
network polling. The [A100 manual, p. 3](https://djmania.gr/manuals/126521_revox_STUDIOART_A100_manual.pdf#page=6)
describes factory control and programming. We haven't established which
processor drives this port or whether it accepts input.

On macOS, use `ioreg -r -c IOUSBHostDevice -l` to find the `IOCalloutDevice`
under `REVOXA100`. With Python 3.12+ and no other serial reader running,
substitute that path below. The [monitor](../tools/standby_serial.py) opens
the port read-only, disables echo, prints only IDs and timer fields, and
restores terminal settings on exit. Keep raw logs private.

```sh
python3 tools/standby_serial.py /dev/cu.usbserial-XXXXXXXX --seconds 30
```

In the service log, `ID:028d` preceded
`{"timersty":1,"delay":60,"remain":57} 37`. The ID matches the group 2
timer read. The JSON matches the network reply and the trailing number
matches its byte count. We also saw `0237`, `023c`, `0303` and `0356` in
the normal poll order. These are diagnostic messages. They do not establish
the binary framing of the internal LS9-to-controller link.

### A100 restart observed over USB

One app restart on LS9 V3957, Controller V44 and Kleernet V3 produced this
sequence. Times are approximate host receipt times relative to `ID:024d`.
The serial device remained connected throughout.

| Seconds | Service log observation |
|---:|---|
| 0.0 | `ID:024d` followed by `{"poweroff":1}` |
| 1.3–2.5 | Volume ramp reached zero, amplifier muted, `close POWER` |
| 3.3 | `LS9 dev Init` and `Open POWER` |
| 40.5 | `LS9 Reboot OK` |
| 41.2–42.2 | `DSP20E Init`, stereo, loudness, volume restored to 27, `READY_FINISH` |
| 43.4–46.5 | Wireless driver opened, `D83 version:3`, `D83_link_ok` |
| 47.1–47.8 | `connect wlan OK`, status polling resumed, `DSP20E Mono` after partner messages |

The log's running timestamp continued across the LS9 restart. This suggests
the logger stayed powered independently. The capture contains controller
diagnostics, with no identifiable Linux bootloader or kernel console.
`DSP20E` and `D83` are log labels. Exact chip part numbers remain unknown.

### DSP20E and the two A100 speakers

We recorded Studioart traffic and read-only service USB output at the same
time. Both speakers were paired over Kleernet during AirPlay playback.
Wireshark flagged gaps in some speaker-to-Mac streams. All 34 observed
sound-setting writes matched USB command IDs in order.

| App control | Network → USB | Observed on this pair |
|---|---|---|
| Volume | Group 2 `0x2A` → `ID:022a` | 27 writes including repeats. The 16 changes after removing consecutive duplicates matched the 16 DSP volume updates in order. |
| Loudness | Group 2 `0x36` → `ID:0236` | Four writes of the already active value 1 produced no DSP change. The change to 0 at frame 1575 muted the DSP for about 0.7 seconds, applied loudness 0 and reapplied volume 37. |
| Switch L/R Channel | Group 2 `0x62` → `ID:0262` | `P100_LR_Invert_Flag` and `LRreverse` both went 0 → 1 → 0. The wireless A100 partner still reported channel 1. This test did not establish an audible channel swap. |

**Volume curve.** Across this recording and the restart, all 34 logged
volume/gain pairs (24 distinct levels between 0 and 37) fit the following
expression within 0.00005 dB.

```text
gain_dB = 50 × log10(max(volume, 1) / 100)
```

For example, volume 0 and 1 both logged −100 dB, 26 logged −29.2513 dB
and 37 logged −21.5899 dB. The same curve fit with Loudness on and off at
13, 15, 17 and 21. These are DSP gain readings. Acoustic response, the
loudness EQ curve and higher volume levels remain unmeasured.

### A100 tone and bass controls

Studioart 1.6.0 showed **Loudness** for the paired A100s during AirPlay
playback. We found no separate bass, treble or tone control in the audio,
pairing or playback screens. The [A100 manual, pp. 14 and 18](https://support-revox.de/download/110/studioart-a100/1252/en-user-manual-studioart-a100_v1-8m2-2.pdf#page=21)
describes Loudness as volume-dependent bass correction. It places **Bass
Boost** in the paired B100 module settings, where it changes the crossover
from 52 Hz (off) to 120 Hz (on). The [S100 manual, p. 16](https://support-revox.de/download/101/studioart-s100/2521/en-user-manual-studioart-s100-audiobar_v1-4m1.pdf#page=18)
documents separate bass and treble sliders for the audiobar.

The fixed-volume test started and finished with Loudness off and volume 26.
Times below are relative to the direct app request in each row, using
the Mac's packet and USB receipt times.

| App frame | Group 2 write | USB DSP mute | DSP loudness | DSP unmute |
|---|---|---|---|---|
| 294 | `0x36 01` | +30 ms | 1 at +221 ms | +729 ms |
| 547 | `0x36 00` | +29 ms | 0 at +221 ms | +736 ms |

Both transitions logged `ID:0236`, a matching `0x35` network reply and
the same DSP gain of −29.251297 dB. The gain value alone cannot measure
the bass response. The separate group 2 `0x48` reply stayed at 0 in both
modes. Neither transition logged `DSP20E tone`. We have only observed
`DSP20E tone:0` during startup and its meaning remains unknown.

#### Bass Boost over TCP

We tested the chief of a two-A100 pair (controller V44, LS9 V3957) at
volume 20 with Loudness off and no B100 attached. The [Revox TCP sheet](https://support-revox.de/download/240/studioart-tcp/1474/studioart-tcp-befehle-1-02.pdf)
prints `basssboost`. Three on/off cycles using that spelling produced no
Bass Boost acknowledgement or USB change. The first cycle also showed
unchanged readback. With **`bassboost`** (two s characters), all six writes
across three cycles produced matching `FlashA bass_boost` and
`BASS_BOOST` messages on USB.

The corrected client produced these results in the local
`a100-tone-20261219-212552.pcapng` capture. The last column is a separate
group 3 read (`0x10` → `0x11`). Multiple clients can receive the same reply.

| TCP request | USB confirmation | TCP confirmation | Readback |
|---|---|---|---|
| Before test | | | #4164 = 0 |
| #4262 `cmd bassboost 1` | `BASS_BOOST:1 OK` at +14 ms | #4286 | #4296 = 1 |
| #4401 `cmd bassboost 0` | `BASS_BOOST:0 OK` at +20 ms | #4425 | #4428 = 0 |

No Bass Boost transition produced a DSP20E mute, tone, gain or Loudness
message. Group 3 reads `0x06`, `0x09` and `0x0C` logged `D83 B100 gain`,
`D83 B100 cross` and `D83 B100 cross` respectively. Their values stayed at
6, 0 and 0 during the first successful cycle. The two cross fields remain
unresolved. We have verified the stored flag and its readback. A fixed-level
frequency response measurement would establish any audible effect on the
A100 pair. The relationship to the B100 crossover still needs a B100 test.

## Inspect the app with Wireshark

From the repository root on macOS, open a saved capture with the
[Lua decoder](../tools/studioart.lua) loaded for this session only.

```sh
/Applications/Wireshark.app/Contents/MacOS/Wireshark \
  -X "lua_script:$PWD/tools/studioart.lua" -r pcaps/speaker.pcapng
```

For a new recording, omit `-r pcaps/speaker.pcapng`. Run Studioart on the
same Mac, select its active network interface and use the capture filter
`host SPEAKER_IP and (tcp port 50007 or tcp port 7777)` with the actual IP.
Start before opening the app. A Mac on the same Wi-Fi usually cannot see a
phone's unicast session. Save locally under `pcaps/`. Keep raw captures,
firmware and dumps private. They can contain credentials and identifiers.

| Wireshark display filter | Use |
|---|---|
| `studioart && (tcp.dstport == 50007 || tcp.dstport == 7777)` | Direct client requests, including reads and empty actions |
| `studioart.op == 0x70` | Mirrored commands from any client, including HA polls |
| `studioart.verb == "bassboost" or (studioart.group == 3 and studioart.cmd == 0x11) or (studioart.group == 255 and studioart.value)` | Bass Boost writes, mirrors, readbacks and confirmations |
| `studioart.timer` | Timer requests, mirrors and readbacks. Active readbacks also have `studioart.remaining`. |
| `studioart.op == 0x01ee` | Cast notification, distinct from `0x00ee` |

For a compact timeline of single-byte controls and recognized verbs, run
the following from the repository root. In the local `speaker.pcapng`,
frames 79 and 85 toggle loudness off and on. Empty commands and longer
binary payloads are omitted by this filter. Remove its last condition to
investigate a new action.

```sh
/Applications/Wireshark.app/Contents/MacOS/tshark -n \
  -X lua_script:tools/studioart.lua -r pcaps/speaker.pcapng \
  -Y 'studioart && (tcp.dstport == 50007 || tcp.dstport == 7777) && (studioart.value || studioart.verb)' \
  -T fields -e frame.number -e frame.time_relative -e _ws.col.Info
```

## Next experiments

1. **DSP20E.** Compare a left-only and a right-only test signal at low
   volume before and after the L/R switch. Check the physical output of each
   speaker against the reported channel. Keep the Wi-Fi multi-room setting
   constant during this test.
2. **App-only settings.** Studioart 1.6.0's English translations include bass
   boost, distance, phase and logo brightness. Check which appear for the
   actual speaker and paired accessories. Record one reversible change per
   file. A label alone cannot identify a command or establish A100 support.
3. **Open implementation.** Make a local speaker simulator from synthetic
   status, playback and volume fixtures. Test HA discovery separately from
   control, event delivery and reconnects. A first milestone is volume sync
   in both directions with the physical speaker disconnected.
4. **Hardware validation.** Record board markings and identify the LS9,
   controller, audio and radio parts. Compare passive serial observations
   with a known app action before assuming TCP bytes cross the UART unchanged.
   For a replacement network board, verify audio clocking, mute and startup
   sequencing. Before any on-device firmware trial, establish a documented
   recovery path and a restorable backup for that exact board. The network
   image alone cannot restore the complete speaker.
