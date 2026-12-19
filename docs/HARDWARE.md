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
| Controller status, update path and LUCI host messages | Separate Atmel controller is the working model for the port 50007 controls. | Exact MCU, board revision and audio wiring are unconfirmed. |
| Decompiled `luci_service` UART code | LS9 and controller exchange LUCI frames with remote ID `0xAAAA` and CRC-16/XMODEM. See [the link section](#ls9-to-controller-link). | Physical pins and the configured baud rate are unmeasured. |
| Service USB log during unknown group 2 reads | The controller logs each forwarded request as `ID:02xx` and unhandled ones as `tunnel: default`. | The log is diagnostic text, not the link itself. |

The [Libre LS9-AC11DBT datasheet, pp. 13–15](https://usermanual.wiki/Libre-Wireless-Technologies/LS9-AC11DBT.User-manual-3586750.pdf#page=13)
lists digital audio over I²S or S/PDIF. It places host UART TX/RX on J1 pins
43/45 for revision 1.1 and 49/51 for revision 1.2. The Linux service contains
both `/dev/ttyS0` and `/dev/ttyS1`. Identify the actual module and board revision
before using any pin assignments. Wireshark records the network side only.

### Working block diagram

Labels in quotes are service-log prefixes. They are not chip part numbers.

```text
 Wi-Fi / AirPlay / Cast / Spotify
              │
   ┌──────────▼───────────┐   UART, LUCI frames    ┌──────────────────────┐
   │ Libre LS9 module     │◄──────────────────────►│ Controller "ATMEL"   │
   │ Marvell, Linux 3.8   │  remote ID 0xAAAA      │ Controller V44       │
   │ ports 7777 and 50007 │  XMODEM host updates   │ mcuType 1            │
   └──────────┬───────────┘                        └─┬───┬───┬───┬───┬────┘
              │ I²S or S/PDIF (datasheet)            │   │   │   │   │
              ▼                                      │   │   │   │   └ debug UART → FTDI
   ┌──────────────────────┐   gain, loudness,        │   │   │   │      "REVOXA100" USB
   │ DSP "DSP20E"         │◄─ mute, delay, mono ─────┘   │   │   └ "FlashA" settings store
   └──────────┬───────────┘                              │   └ keys "TK", LEDs, battery,
              ▼                                          │     power rail ("POWER")
   amplifier "DSPD amp mute" ◄───────────────────────────┤
                                                         ▼
                                     Kleernet radio "D83" V3 ↔ partner A100 / B100
```

The diagram combines firmware facts with log observations. The audio path
from the LS9 to the DSP comes from the module datasheet. The A100 wiring
itself is unverified.

## Service USB

The connected A100 identified itself on macOS as `REVOXA100`, FTDI
`0403:6001`, with the built-in AppleUSBFTDI driver. At **115200 baud, 8N1**,
the service port printed command IDs and status messages during ordinary
network polling. The [A100 manual, p. 3](https://djmania.gr/manuals/126521_revox_STUDIOART_A100_manual.pdf#page=6)
describes factory control and programming. The port carries the controller's
diagnostics. It logs `FlashA`, `DSP20E` and `D83` decisions, kept running
across an LS9 restart, and prints `tunnel: default` for forwarded requests
the controller does not handle. Whether it accepts input remains untested.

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

The DSP initialisation in that restart logged these parameters in order.
They are a checklist for a replacement controller. The unit and meaning in the
last column are inferences unless the log states them.

| Log line | Value | Reading |
|---|---|---|
| `DSPD para init` | | Separate `DSPD` stage initialised about 0.7 s before `DSP20E Init` |
| `DSP20E Init` | twice | Init repeated within 0.8 s |
| `DSP20E tone` | 0 | Only tone write seen. No app action changed it. |
| `DSP20E Stereo`, `DSP20E LR`, `DSP LR` | | Stereo mode before pairing, normal channel order |
| `DSP20E loudness` | 1 | Stored Loudness flag |
| `DSP20E Volume dB` / `Volume` | −28.4318 / 27 | Stored volume on the documented curve |
| `DSP20E GainAdjust` | `0dB`, then `else` | A gain trim branch. Purpose unknown. |
| `DSP20E delay` | 912 | Possibly samples, 19 ms at 48 kHz. Unconfirmed. |
| `DSP20E ch` | 1 | Matches the partner's `channel` 1 |
| `DSPD amp mute` | 0 before `READY_FINISH`, 1 again 1.4 s later | Probably an amplifier mute, separate from `DSP20E Mute` |
| `DSP20E Mono` | | Applied after the Kleernet partner linked |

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

#### What the app can send, and what the A100 answers

Studioart 1.6.0 for iOS is a Flutter app with unobfuscated Dart names. Its
`App.framework` contains `sendBass`, `sendTreble`, `sendD83BassBoost2`,
`sendD83Gain`, `sendD83Phase`, `sendAllGainA100`, `sendAllDistA100`,
`sendAllSubGain`, `sendAllSubDist`, `sendCenterGain`, `sendTvBoost`,
`sendHDMI1Boost`–`sendHDMI3Boost`, `sendWidenEffect`, `sendXStereo` and
`sendDownmix`, and also `allSoundSettingsGet`. The names alone do not say
which product shows each control.

The function at `0x166508` in that binary dispatches incoming port 50007
replies by group and command. It recognises 49 pairs. The group 2 replies
`0x71`, `0x74`, `0x7A`, `0x7D`, `0x80`, `0x83`, `0x88`, `0x8B`, `0x91`,
`0x94` and `0x97` never appeared in A100 traffic. The
[protocol notes](PROTOCOL.md#replies-the-studioart-app-recognises) list all
49 pairs.

Each of those replies is the middle of a get/reply/set triplet, so the
preceding command is a read. Reading all 11 on the chief A100 (controller V44)
with USB attached produced the following.

| Get | Network reply | USB |
|---|---|---|
| `0x47` (known) | `0` | `ID:0247` |
| `0x70`, `0x73`, `0x79`, `0x7C`, `0x7F`, `0x82`, `0x87`, `0x8A`, `0x90`, `0x93`, `0x96` | none | `ID:02xx`, then `tunnel: default` |

The controller received every request and fell through to its default
handler. **A100 V44 has no command for bass, treble or the other S100-style
sound settings.** The DSP's tone setting is written only during startup. A
replacement controller could add tone control, but no stock A100 path
exists. We have not traced the group 3 replies (`0x2F`–`0x64`) that the app
also recognises. The earlier group 3 sweep found the A100 silent there,
which fits B100 or S100 features.

#### Bass Boost over TCP

We tested the chief of a two-A100 pair (controller V44, LS9 V3957) at
volume 20 with Loudness off and no B100 attached. The [Revox TCP sheet](https://support-revox.de/download/240/studioart-tcp/1474/studioart-tcp-befehle-1-02.pdf)
prints `basssboost`. Three on/off cycles using that spelling produced no
Bass Boost acknowledgement or USB change. The first cycle also showed
unchanged readback. With **`bassboost`** (two s characters), all six writes
across three cycles produced matching `FlashA bass_boost` and
`BASS_BOOST` messages on USB.

The corrected client produced these results in a combined TCP and USB
recording. The last column is a separate group 3 read (`0x10` → `0x11`).
Multiple clients can receive the same reply.

| TCP request | USB confirmation | TCP confirmation | Readback |
|---|---|---|---|
| Before test | | | 0 |
| `cmd bassboost 1` | `BASS_BOOST:1 OK` at +14 ms | console frame | 1 |
| `cmd bassboost 0` | `BASS_BOOST:0 OK` at +20 ms | console frame | 0 |

No Bass Boost transition produced a DSP20E mute, tone, gain or Loudness
message. Group 3 reads `0x06`, `0x09` and `0x0C` logged `D83 B100 gain`,
`D83 B100 cross` and `D83 B100 cross` respectively. Their values stayed at
6, 0 and 0 during the first successful cycle. The two cross fields remain
unresolved. We have verified the stored flag and its readback.

Across all six successful writes, the controller logged only
`FlashA bass_boost` and `BASS_BOOST`. Loudness changes, by contrast, mute
the DSP, write `DSP20E loudness` and reapply volume. The A100 stores Bass
Boost without any logged DSP write. The manual describes it as a B100
crossover setting. So we expect **no acoustic change on an A100 pair without
a B100**. A missing log line is not proof, so we measured it.

The [acoustic A/B tool](../tools/acoustic_ab.py) plays stepped sine tones
from 31 Hz to 2 kHz through the speaker's own `cmd url` player. It fixes the
volume, switches Loudness off and records with the Mac microphone, cycling
Bass Boost off, on, off, on. It first records the room's noise floor. It
then reports each tone's level and the difference, and restores the previous
volume, Loudness and Bass Boost. It needs ffmpeg and microphone permission
for the terminal. It interrupts playback and makes the speakers audible.

```sh
python3 tools/acoustic_ab.py SPEAKER_IP --volume 30 --mic 0
```

**First in-room result, 2026-12-19.** Chief A100 of the pair, controller
V44, no B100, volume 30, Loudness off, -12 dBFS tones. The MacBook Pro's
built-in microphone was at its normal desk position, not near-field. Values
are band levels in dBFS, means of two runs each.

| Tone | Noise | Off | On | On − off | Off-run spread | Usable |
|---:|---:|---:|---:|---:|---:|---|
| 31–40 Hz | −93 / −84 | −94 / −85 | −100 / −89 | −6 / −4 | 6 / 5 | no, at noise |
| 50 Hz | −82 | −73.4 | −74.5 | −1.1 | 0.8 | marginal |
| 63–100 Hz | −71 to −65 | −69 to −74 | −72 to −77 | −3 to −4 | 1.5–2.9 | no, at noise |
| 125 Hz | −76 | −67.5 | −68.1 | −0.6 | 0.6 | marginal |
| 160 Hz | −89 | −75.7 | −76.1 | −0.4 | 0.3 | yes |
| 200–500 Hz | −80 to −86 | −75 to −87 | −76 to −87 | −0.3 to −1.1 | 0.3–1.6 | marginal |
| 1 kHz | −101 | −85.8 | −86.5 | −0.7 | 0.4 | yes |

Two consistent effects appear. Above 125 Hz, every "on" run was about
0.5–1 dB lower, including at 1 kHz. A broadband offset this small fits a
drift between runs, since "on" always followed "off". It does not fit a
bass change. **Bass Boost changed nothing above about 125 Hz by more than
about 1 dB.** Below 125 Hz, "on" read 1–6 dB lower. That direction would
fit an A100 high-pass moving up to hand bass to a missing B100. But those
tones were within 10 dB of the room's noise, which itself varied by several
dB, so this measurement cannot support that reading.

A decisive bass measurement needs the microphone within a few centimetres
of the woofer (near-field), or a measurement microphone. Higher volume also
helps. The first attempt failed because playback started about 15 s after
`cmd url`. The tool now waits for the speaker's HTTP request and records a
longer window. The built-in microphone also delivered short blocks of
digital silence. The tool marks those rows instead of averaging them.

**`cmd url` on A100 V44** plays an MP3 over plain HTTP. The speaker sends
`HEAD`, then `GET`, and the playback read reports source `31` with
`state` 1 while it plays.

## LS9 to controller link

The table and frame layout come from the decompiled `/system/bin/luci_service`
in build 3957 (SHA-256 `3894bc68…5ec04e`). Addresses are Ghidra addresses
with image base `0x10000`. The traffic further down comes from the LS9's own
log of the link. Nothing here was measured on the board's wires.

| Item | Finding | Where |
|---|---|---|
| Devices | Opens both `/dev/ttyS0` and `/dev/ttyS1` and fails if either is missing | `0x2211c` |
| Enable | NV `hostpresent` (uid `0x10`) must be `1`. The A100 reads `1`. | `0x222ec` |
| Baud rate | NV `HOST_BAUDRATE` (uid `0x61`) selects 9600, 19200, 38400, 57600 or 115200. Another value leaves the port setting unchanged. **The A100 reads 115200.** | `0x2211c` and table |
| Writes | `write()` on the second descriptor | `0x21f60` |
| Reads | `ioctl(fd, 0x1234, buf)` on the first descriptor, polled every millisecond, into a ring buffer | `0x21978` |
| CRC | Checked when the received CRC field is non-zero, or always when NV `CRCenable` (uid `0xDC`) matches. The A100 reads `false`. | `0x21978` |
| Other NV | `UART_Mode` 0, `MCUVersion` 44, `MCULatency` 0, `xmodem_pkt_size` 128, `LSHOST` 0, `HostUiEnabled` 1 | read over LUCI `0xD0` |
| Host update | XMODEM over `/dev/ttyS0` (`XmodemTransfer`, `library_fw_update.so`) | separate binaries |

The UART frame is the same 10-byte LUCI header used on port 7777. The
serializer at `0x1fa72` writes it.

```text
offset 0  u16 BE  remote ID     0xAAAA on the UART, 0x0000 on port 7777
offset 2  u8      command type  1 or 2 on the wire (the "VV" byte)
offset 3  u16 BE  message ID    LUCI op, e.g. 0x70 Tunnel Data
offset 5  u8      status        0 push, 1 reply, 2 error. The UART reader requires 0.
offset 6  u16 BE  CRC           CRC-16/XMODEM (poly 0x1021, init 0)
offset 8  u16 BE  length        payload bytes
offset 10         payload
```

The CRC covers bytes 0–5, the length and the payload, with the CRC field
left out. The empty Cast notification captured on port 7777,
`00 00 02 01 EE 01 30 91 00 00`, has CRC `0x3091`, matching this algorithm.
The reader drops frames whose remote ID is not `0xAAAA` and answers a CRC
mismatch with status 4. Port 50007 requests reach the controller as LUCI
`Tunnel Data`. The controller's log line `tunnel: 023D 34 {...}` names
group 2, command `0x3D` and a 34-byte JSON payload.

### Root shell on the LS9

Build 3957 offers two network shells, both root and without a password.

- **Telnet** on port 23 is active when NV `telnet` is 1, which the speaker's
  web page `select_telnet_adb.asp` sets. It was on for this A100.
- **SSH** is Dropbear (`/usr/bin/sshd -G -r /etc/rsa_host_key -F` in
  `init.rc`). The service is disabled. Run `start sshd` from the telnet shell
  once per boot. It offers only an `ssh-rsa` host key and SHA-1 algorithms,
  so current OpenSSH needs these options:

```sh
ssh -o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedAlgorithms=+ssh-rsa \
  -o KexAlgorithms=+diffie-hellman-group14-sha1 root@SPEAKER_IP
```

SSH gives clean command output and file copies, which suits scripted work.
The host key ships in the firmware, so it is probably the same on every unit
and does not authenticate a particular speaker. Both shells run as root on a
device that holds the Wi-Fi credentials. Switch them off when not in use.

### Traffic observed on the link

`luci_service` logs each frame on this link under the Android tag `luciUART`.
[`tools/host_link_log.py`](../tools/host_link_log.py) reads that log over
telnet, or over SSH with `--ssh`. It is read-only and masks credentials and
addresses. The log names the remote, message ID, type, status and length of
each received frame, and the message ID and size of each sent frame. Most
binary payloads are not printed.

```sh
python3 tools/host_link_log.py SPEAKER_IP --live 30
```

**Every frame is acknowledged.** After each controller frame, the LS9 sends
an empty frame (10-byte header, length 0) with the same message ID. Only one
port 50007 request is in flight at a time. The next one follows about
100 ms after the controller's reply.

**Port 50007 is a tunnel the controller opens.** At boot the controller
sends `Tunnel Start` (`0x6F`) with the ASCII payload `50007`. Each port
50007 request then reaches it as `Tunnel Data` (`0x70`) whose payload is the
raw 5-byte binary frame (`[len][group][cmd]`). The reply is the complete
binary frame wrapped the same way. The sizes match: 297 = 5 + the 292-byte
device status, 128 = 5 + the 123-byte multi-room JSON, 24 = 5 + the 19-byte
Bass Boost JSON.

**Boot handshake.** One restart of the chief A100, in order. The LS9 had just
restarted and its clock was not yet set.

| Direction | Message | Payload |
|---|---|---|
| LS9 → ctrl | `RemoteUI` `0x2A` | 655-byte BrowseView JSON (the home menu) |
| LS9 → ctrl | `UART_READY` `0xAAAA` | 5 bytes, binary |
| LS9 → ctrl | `netstatus` `0x7C` | `0#1,0#2,0#3,0#4,0` (no network yet) |
| ctrl → LS9 | `Host version info` `0x06` | `44`, the controller version |
| ctrl → LS9 | `Device Name` `0x5A`, get | LS9 replies with the speaker name |
| ctrl → LS9 | `NV Read` `0xD0` `READ_netif` | `netif:auto` |
| ctrl → LS9 | `Version info` `0x05`, get | `3957` |
| ctrl → LS9 | `Device Mac ID` `0x5B` | LS9 replies with the Ethernet and Wi-Fi MACs |
| ctrl → LS9 | `volume control` `0x40` | the controller's stored volume, echoed by the LS9 |
| LS9 → ctrl | `netstatus` `0x7C` | `1#1,1#2,0#3,0#4,0` once Wi-Fi is up |
| LS9 → ctrl | `ddms ssid` `0x69`, `ddms status` `0x67` | DDMS name, `FREE,STEREO,…` |
| ctrl → LS9 | `Tunnel Start` `0x6F` | `50007` |
| ctrl → LS9 | `Device Mac ID` `0x5B` | `IPADDR`, answered with the zero-padded IP |
| ctrl → LS9 | `NV Read` `READ_ssid`, `READ_passphrase` | **LS9 returns the Wi-Fi SSID and passphrase in clear** |
| ctrl → LS9 | `DeviceBandwidth` `0xFD` | `5G:116`, the Wi-Fi band and channel |
| LS9 → ctrl | `FirmUpg_reb_internet` `0xDF` | `NO_UPDATE` |

The controller's USB log for the same restart shows `LS9 Reboot OK`, then the
DSP initialisation, then the Kleernet radio choosing `Band Channel 6` and
later `5`. A radio that learns the Wi-Fi channel first probably uses it to
avoid interference. That is an inference. The controller holds the Wi-Fi
passphrase, so a dump of its flash may contain it.

**Steady state.** About every 20 s the controller sends `netstatus` and an
`RSSI` get (`0x97`, type 1). The LS9 answers `1#1,1#2,0#3,0#4,0` and the Wi-Fi
signal in dBm, such as `-71`. The device status reports `RSSI` 3 (bad)
around `-71`. When the controller answers a group 3 `0x03` multi-room read,
it also sends `SETSTEREO` on `speaker type` (`0x6A`). The LS9 replies with
`ddms status` (`0x67`) and copies it to every port 7777 client. **This is why
a `0x67` push follows every multi-room read.** A network volume change makes
the controller push the new value to the LS9 with `volume control` (`0x40`).
NV reads by network clients on `0xD0` are also copied to the controller.

**Getting the controller image.** The LS9 does not contain it.
`library_fw_update.so` downloads a host image and sends it with XMODEM. On
2026-12-19 the configured `update.revox.de/Studioproducts/A100ATMEL/fw_update.xml`
returned HTTP 200 with an empty body. Options are an old update package, a
capture of the XMODEM transfer during an official update, or reading the
MCU directly once it is identified. Reading the MCU may be blocked by its
lock bits.

**For a replacement controller.** The observed contract gives a first
checklist.

1. Speak LUCI at 115200 baud with remote ID `0xAAAA` and a zero CRC.
2. After `UART_READY`, send `Host version info`, read the name, versions and
   MACs, and push the stored volume.
3. Send `Tunnel Start` `50007`, then answer every `Tunnel Data` frame with
   one complete port 50007 reply. The [protocol tables](PROTOCOL.md) define
   those replies.
4. Poll `netstatus` and `RSSI` for the device status JSON. Send
   `SETSTEREO` when answering multi-room reads.
5. Reproduce the DSP startup sequence, amplifier mute and Kleernet radio
   handling, which have no LUCI side.

A logic-analyser capture of the real UART should confirm the byte layout,
for example whether the controller sends zero CRCs.

## Inspect the app with Wireshark

From the repository root on macOS, open a saved capture with the
[Lua decoder](../tools/studioart.lua) loaded for this session only.

```sh
/Applications/Wireshark.app/Contents/MacOS/Wireshark \
  -X "lua_script:$PWD/tools/studioart.lua" -r pcaps/CAPTURE.pcapng
```

For a new recording, omit `-r pcaps/CAPTURE.pcapng`. Run Studioart on the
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
the following from the repository root. Empty commands and longer binary
payloads are omitted by this filter. Remove its last condition to
investigate a new action.

```sh
/Applications/Wireshark.app/Contents/MacOS/tshark -n \
  -X lua_script:tools/studioart.lua -r pcaps/CAPTURE.pcapng \
  -Y 'studioart && (tcp.dstport == 50007 || tcp.dstport == 7777) && (studioart.value || studioart.verb)' \
  -T fields -e frame.number -e frame.time_relative -e _ws.col.Info
```

## Next experiments

1. **Bass Boost below 125 Hz.** The in-room run found no change above
   125 Hz. Repeat with the microphone near-field at the woofer, or with a
   measurement microphone, to settle the 31–100 Hz region.
2. **UART capture.** The LS9's log already shows the message flow. Find the
   host UART on the board and confirm the bytes with a logic analyser at
   115200 baud, including whether CRCs are zero.
3. **Controller identity.** Record the markings of the controller, DSP,
   amplifier and Kleernet module, and look for a programming header. Check
   whether the debug UART accepts input before writing anything to it.
4. **Controller image.** Look for an archived A100ATMEL update package, or
   capture the XMODEM stream during an official update.
5. **DSP20E channel test.** Compare a left-only and a right-only test signal
   at low volume before and after the L/R switch. Keep the Wi-Fi multi-room
   setting constant during this test.
6. **Group 3 app replies.** The app recognises group 3 replies `0x2F`–`0x64`
   that the A100 never sends. A B100 or S100 is needed to map them.
7. **Open implementation.** Make a local speaker simulator from synthetic
   status, playback and volume fixtures. A first milestone is volume sync in
   both directions with the physical speaker disconnected.
8. **Recovery first.** Before any on-device firmware trial, establish a
   documented recovery path and a restorable backup for that exact board. The
   network image alone cannot restore the complete speaker, and the
   controller image is not yet in hand.
