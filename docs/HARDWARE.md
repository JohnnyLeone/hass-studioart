# A100 hardware and open firmware research

The [implementation and recovery plan](LS9_USERSPACE.md) starts with
a temporary player on stock LS9 Linux. V44 retains control of power,
battery, amplifier and radio functions. The [wire protocol](PROTOCOL.md)
describes the existing Home Assistant interface.

## What we know

| Evidence | Finding | Limit |
|---|---|---|
| 110 group 2 `0x38` replies across 11 local captures | LS9 V3957, Controller V44, Kleernet V3, `mcuType=1` throughout | One observed configuration. We need separate S100 evidence. |
| Three extracted `83_IMAGE_NETWORK*` images | All report build 3957 in `system/build.prop`. The LUCI service is 32-bit ARM Linux. The modules directory is `3.8.13-mrvl`. | A common build ID does not imply identical images. |
| `system/bin/startup.sh`, `sbin/unmute_audio.sh` | Separate LUCI, device and streaming services. The audio script uses ALSA mixer controls and playback. | The scripts do not identify the speaker's DAC or amplifier. |
| A100 `/proc/mtd` snapshot | 256 MiB whole NAND device (`mv_nand`), 40 MiB rootfs, 125 MiB app, paired boot image partitions and device-specific storage | The whole device overlaps the partitions. Two boot partitions do not prove rollback works. |
| Controller status, update path and LUCI host messages | Separate Atmel controller is the working model for the port 50007 controls. | Exact MCU, board revision and audio wiring are unconfirmed. |
| Decompiled controller image (V44) | SAMD20-class peripherals and pins: LS9 link on SERCOM4 (PB12/PB13), service console on SERCOM5 (PA24/PA25), battery ADC on PA10, three bit-banged I²C buses (DSP, Kleernet, panel), MBR3 touch chip and IS31FL3218-class LED driver on the panel bus. See the [pin map](#controller-firmware-image). | Static. Chip markings and the leftover pins need the board. |
| Live captures on an A100 V44 pair | Touch panel, swipe gestures, power actions, source handover and a third-party player taking the audio output all confirmed. See [touch keys](#controller-firmware-image) and [source handover](#source-handover). | One speaker pair, one firmware version. |
| A100 V44 pair with B100 V15/3 | [Gain, phase and Bass Boost](#paired-b100-controls) verified with Studioart, TCP and service USB. Bass Boost selects crossover code 14 or 70. | No acoustic measurement of crossover frequency. |
| Decompiled `luci_service` UART code | LS9 and controller exchange LUCI frames with remote ID `0xAAAA` and CRC-16/XMODEM. See [the link section](#ls9-to-controller-link). | Physical pins are unmeasured. |
| LS9 root shell, `/proc` and `/sys` | Controller link is UART0 (`/dev/ttyS0`, 16550A, 115200 baud). WM8904 codec, PMIC and crypto chip on I²C. Playback is 48 kHz, 32-bit stereo. See [the LS9 inventory](#ls9-module-inventory). | Says nothing about the controller board. |
| Service USB log during unknown group 2 reads | The controller logs each forwarded request as `ID:02xx` and unhandled ones as `tunnel: default`. | The log is diagnostic text, not the link itself. |

The [Libre LS9-AC11DBT datasheet, pp. 13–15](https://usermanual.wiki/Libre-Wireless-Technologies/LS9-AC11DBT.User-manual-3586750.pdf#page=13)
lists digital audio over I²S or S/PDIF. It places host UART TX/RX on J1 pins
43/45 for revision 1.1 and 49/51 for revision 1.2. On the A100 the link is
the SoC's UART0 (`/dev/ttyS0`). Identify the actual module and board revision
before using any pin assignments. Wireshark records the network side only.

### Working block diagram

Labels in quotes are service-log prefixes. They are not chip part numbers.

```text
 Wi-Fi / AirPlay / Cast / Spotify
              │
   ┌──────────▼───────────┐   UART, LUCI frames    ┌──────────────────────┐
   │ Libre LS9 module     │◄──────────────────────►│ Controller "ATMEL"   │
   │ Marvell Berlin 2×A7  │  ttyS0, 115200 baud    │ Controller V44       │
   │ WM8904 codec, Linux  │  remote ID 0xAAAA      │ mcuType 1            │
   │ ports 7777 and 50007 │  XMODEM host updates   │                      │
   └──────────┬───────────┘                        └─┬───┬───┬───┬───┬────┘
              │ 48 kHz 32-bit stereo (I²S or analog) │   │   │   │   │
              ▼                                      │   │   │   │   └ debug UART → FTDI
   ┌──────────────────────┐   gain, loudness,        │   │   │   │      "REVOXA100" USB
   │ DSP "DSP20E"         │◄─ mute, delay, mono ─────┘   │   │   └ "FlashA" settings store
   └──────────┬───────────┘                              │   └ keys "TK", LEDs, battery,
              ▼                                          │     power rail ("POWER")
   amplifier "DSPD amp mute" ◄───────────────────────────┤
                                                         ▼
                                     Kleernet radio "D83" V3 ↔ partner A100 / B100
```

The diagram combines firmware facts, LS9 observations and controller log
labels. Whether the DSP takes the LS9's digital stream or the WM8904's
analog output is unverified, as is the rest of the A100 wiring.

## Service USB

The connected A100 identified itself on macOS as `REVOXA100`, FTDI
`0403:6001`, with the built-in AppleUSBFTDI driver. At **115200 baud, 8N1**,
the service port printed command IDs and status messages during ordinary
network polling. The [A100 manual, p. 3](https://djmania.gr/manuals/126521_revox_STUDIOART_A100_manual.pdf#page=6)
describes factory control and programming. The port carries the controller's
diagnostics. It logs `FlashA`, `DSP20E` and `D83` decisions, kept running
across an LS9 restart, and prints `tunnel: default` for forwarded requests
the controller does not handle. A later test confirmed that the same port
accepts input for the [controller shell](#controller-firmware-image).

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

The log's running timestamp continued across the LS9 restart. The
[controller boot trace](A100_BOOT.md) shows that the restart handler calls
the close and open sequences directly, keeping the MCU running. The capture contains controller
diagnostics, with no identifiable Linux bootloader or kernel console.
`DSP20E` and `D83` are log labels. `DSP20E` names one of three DSP programs,
and the chip is most likely an Analog Devices ADAU1761. See
[DSP chip and programs](#a100-dsp-chip-and-programs).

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
| `DSP20E GainAdjust` | `0dB`, then `else` | The two [gain trims](#a100-dsp-chip-and-programs): makeup 0 dB, then the per-source gain for a network source |
| `DSP20E delay` | 912 | Samples, 19 ms at 48 kHz, confirmed by the [parameter map](#a100-dsp-chip-and-programs) |
| `DSP20E ch` | 1 | Matches the partner's `channel` 1 |
| `DSPD amp mute` | 0 before `READY_FINISH`, 1 again 1.4 s later | Probably an amplifier mute, separate from `DSP20E Mute` |
| `DSP20E Mono` | | Applied after the Kleernet partner linked |

### A100 DSP chip and programs

The controller drives the DSP over its bit-banged I²C bus (PA20/PB17) at
8-bit address `0x70` (7-bit `0x38`). The writer at `0x3AE5C` sends a 16-bit
register address and then the data. Its boot sequence writes:

- `0x4000` (1 byte), then `0x4002` (6 bytes)
- a run of control registers from `0x4008` to `0x4036`
- `0x40C0`–`0x40F9`, including `0x40EB`, `0x40F5` and `0x40F6`
- program RAM from `0x0800` in five chunks
- parameter RAM from `0x0000`

That is the register map of the Analog Devices **ADAU1761** SigmaDSP codec
as SigmaStudio exports it:

| Address | ADAU1761 register |
|---|---|
| `0x4000` | clock control |
| `0x4002` | PLL control (6 bytes) |
| `0x40EB` | DSP sampling rate |
| `0x40F5`, `0x40F6` | DSP enable and DSP run |
| `0x40F2`–`0x40F4` | serial routing and pin setup |
| `0x40F8`, `0x40F9` | serial-port sampling rate and clock enable |
| `0x4036` | dejitter control |

The I²C address is one of the four the ADAU1761 supports, and the program
sizes fit its 1024-instruction RAM. The chip itself was not inspected, and
the related ADAU1781 uses a similar register layout. So read this as
"ADAU1761 family". The B100 uses a different chip, an ADAU1701-style part
at 7-bit address `0x34` (see [B100 firmware (V15)](#b100-firmware-v15)).

**Three programs.** The selector at `0x3A73C` loads one of three complete
downloads, each twice with 100 ms in between:

| Mode | Log | Loader | Program RAM | Parameter RAM | Selected when |
|---|---|---|---|---|---|
| 0 | `DSP20E Init` | `0x2D818` | 4860 bytes (972 instructions) | 1548 bytes (387 words) | Default: no B100, or Bass Boost off |
| 1 | `DSP21E Init 2_1` | `0x2DAB8` | 4180 bytes (836 instructions) | 1176 bytes (294 words) | A B100 is linked **and** Bass Boost is on |
| 2 | `DSPTE Init` | `0x2DD54` | 710 bytes (142 instructions) | 104 bytes (26 words) | Factory test mode (shell `Enter into test mode`) |

The decision is made at `0x2B124`–`0x2B20A`, in the same block that sets
the B100 crossover to 70 or 14:

1. Test mode (`0x20000150` + 9) selects mode 2.
2. Otherwise, if a B100 is stored (`0x20001B74`) and the Bass Boost flag is
   set (`0x3D8A8`), the controller selects mode 1.
3. Otherwise it selects mode 0, unless the current source (`0x20001324` +
   `0x31`) is 30. In that case the previous mode stays. Source 30 is audio
   received over the Kleernet radio, so a secondary speaker keeps the
   program the chief chose.

The chosen mode is kept at `0x20000150` + 17. When it changes, the main
loop (`0x30F66`) calls `0x3A334`. That routine logs `DSPA mode:%d %d`,
reloads the program, then reapplies tone 0, the stored channel and stereo
settings, loudness, volume and delay (`0x37098`).

What that means for a paired B100:

- **Bass Boost off:** the A100 keeps its stereo program and the B100 sits
  at 50 Hz (code 14). The sub only extends the bottom octave.
- **Bass Boost on:** the A100 switches to the 2.1 program, and the B100
  moves to 123 Hz (code 70). The 2.1 program high-passes the A100 at
  about 85 Hz instead of 42 Hz (see [filters and bass dynamics](#a100-dsp-chip-and-programs)).

The mode also travels in partner messages. The A100 partner handler
stores a mode of 0–2 from an incoming message (`0x2ABF4`), so a secondary
probably follows the chief. Byte 7 of the B100
mute and unmute messages carries it too, but the B100 ignores it.

**Inputs, radio feed and outputs (static, 2026-12-20).** The start of
both programs (PC 34–232) and their end are the same:

| PC | Signal | Meaning |
|---|---|---|
| 34–41 | D1FB4/D1FB5 → D0/D1, D1FA4/D1FA5 → D2/D3 | Two stereo input pairs |
| 145–156 | D0/D1 × 2.51 (+8 dB) or D2/D3, chosen by `ch` (P41/P42) | Analog IN uses the first pair, every other source the second |
| 170–204 | × per-source gain (P51/P52), then × 1, 3.16 or 10.6 (P60–P62) | GainAdjust |
| 205–208 | × 0.316 (−10 dB) → D1FAD/D1FAC | **Feed to the Kleernet radio**, taken before EQ and volume |
| 209–232 | delay P63, L/R swap P65/P66, mono P67/P68 | Into the main EQ |
| 935–953 | channel A + beep (P9 oscillator, D6); channel B × −1 (P385); both × Mute (P386) → D1FB6/D1FB7 | Outputs, one in inverted polarity |

The DSP init (`0x37098` → `0x3A38C`) routes the input per source:

| Source | `ch` | PB09 | PA04 | Delay |
|---|---|---|---|---|
| Analog IN (25) | 0 (first pair, +8 dB) | low | high | 912 samples |
| Network sources | 1 (second pair) | high | low | 912 samples |
| Radio audio (30, shell `selectchannel:D83`) | 1 (second pair) | low | low | 0 |

So the second pair carries either the LS9's I²S or the radio's audio,
probably through an external switch driven by PB09/PA04. The chief sends
its selected input to the radio at −10 dB, before EQ, volume and the bass
stages. Partners get the volume as a number and apply it themselves, which
matches the B100 taking volume from the partner messages. A secondary A100
plays that feed as source 30 with +10 dB makeup and no delay. The chief
delays its own output by 912 samples (19 ms), which presumably matches the
radio link's latency so both speakers stay in step. The opposite polarity
of the two outputs probably suits the amplifier wiring, which was not
inspected. Outputs D1FC6/D1FC7 (PC 12, 967) were not identified.

**Analog IN detection (Aux-In trigger).** The controller decides when
to switch to Analog IN, using a level from the DSP:

1. PC 142–144 sum the Analog IN pair, D0 + D1 → D1B. That is before the
   +8 dB stage (P39/P40) and before the per-source gain (P51/P52) that
   High Sensitivity raises.
2. PC 157–177 run a level detector on D1B and write the result into
   parameter word 53. Words 48–50 are operands of that detector; their
   exact role was not decoded.
3. Once a second, `0x38F94` reads word 53 back over I²C (`0x3D928`,
   address `0x70`). The stereo and 2.1 readers (`0x3C594`, `0x3C5BC`)
   use address `0x35`, the test program's (`0x3C5E4`) uses `0x15`.
4. A reading above 2048 (2048 / 2²³ ≈ −72 dB in 5.23 format) counts as a
   signal and holds "present" for 10 more checks, about 10 s.
5. The main loop (`0x31CBA`) switches only when that state changes, while
   the speaker is not playing radio audio (source 30) and the trigger is
   on (`0x3CF2C`, the `DisAutoAux` flag).

The threshold is fixed in the controller and the detector sits before
every gain stage. So **Aux-In trigger High Sensitivity** only boosts the
signal, as the app describes, and does not make the trigger more
sensitive. The level scale of the detector word is inferred from the
5.23 format. Its exact detector law was not decoded, and the threshold
was not measured in volts.

**Filters and bass dynamics (static, 2026-12-20).** Parameter RAM holds
28-bit 5.23 values in 4 bytes. Values of 16 and above are negative. The
A100 programs use the same 40-bit instruction layout as the
[B100 program](#b100-sigmadsp-program), with two differences. Parameter
operands are plain indices (`P9`, the beep, appears as operand 9), not
`0x200 + n`. A filter section is nine words, with single-precision
operations (`0x2000`, `0x2200`, `0x3400`, `0x2200` ×4, `0xE200`,
`0xF200`). Data indices show how the sections chain. Run the
[offline decoder](../tools/a100_dsp.py) against the carved controller image:

```sh
python3 tools/a100_dsp.py fw/host-images/A100_ATMEL_host.bin
```

It lists the filter sections and every detector table, which it locates
from the program code (decay operand and indexed reads), and prints the
model responses below.

**Main EQ.** Each program runs one series chain per channel, left and
right interleaved: PC 233–440 in `DSP20E` (12 sections, D80C → … → D896
and D80F → … → D89C) and PC 233–422 in `DSP21E` (11 sections).

| Section | `DSP20E` (stereo) | `DSP21E` (2.1) |
|---|---|---|
| Bass | Cuts near 164 Hz (−5 dB) and 94 Hz (broad, −14 dB), +5.4 dB near 74 Hz, a broad −25 dB cut centred on 50 Hz, then a resonant 2nd-order high-pass (−3 dB at 42 Hz, +3.3 dB near 57 Hz) | Cuts near 152 Hz (−7 dB), 50 Hz (−15 dB) and 136 Hz (−12 dB), then a 2nd-order high-pass (−3 dB at **85 Hz**) |
| Mid and treble | Cuts of 2–5 dB at 0.8, 1.33, 2.5, 3.35, 4.8 and 7.5 kHz, and a +4 dB lift around 16 kHz | Identical |

On its own this chain is 13–23 dB lower below 160 Hz than at 1 kHz. Two
more stages explain why.

**Dynamic bass bands.** After loudness and volume (PC 470–590, with the
same ×1.18/×1.14 constants as the [B100 Loudness](#b100-loudness)), each
channel splits off narrow bass bands. Each band has a level-dependent
gain from a 33-entry table with a peak detector, the SigmaStudio peak
block the B100 also uses. The program then mixes `x − w·band +
gain·w·band`. In `DSP20E` the 50 Hz weight `w` = 0.631 (P286–P291)
cancels the band filter's +4 dB peak, so unity gain leaves the signal
unchanged.

| Program | Band | Low-level gain | Knee | Above the knee | Hold, decay |
|---|---|---|---|---|---|
| `DSP20E` | 50 Hz band-pass, Q ≈ 3.5 (P194, P199) | +20 dB | ≈ −47 dB | band output held near −27 dB | 30 ms, ≈121 dB/s |
| `DSP20E` | 94 Hz band-pass, Q ≈ 1.8 (P292, P297) | +15 dB | ≈ −27 dB | band output held near −12 dB | 30 ms, ≈121 dB/s |
| `DSP21E` | 136 Hz band-pass into a 180 Hz low-pass (P189/P194, P199/P204) | +12 dB | ≈ −21 dB | band output held near −9 dB | 30 ms, ≈121 dB/s |

**Broadband limiter.** Between volume and the bass bands, both programs run
one stereo-linked limiter: PC 592–661 in `DSP20E`, around PC 609 in
`DSP21E`. Its detector reads both channels after the volume stage (D8BD
and D8BE in `DSP20E`). The resulting gain multiplies both channels, so the
stereo image does not shift. The table is longer than the band tables: 45
entries (P143–P187 and P138–P182), followed by hold and decay. The decay
operand sits 46 words after the table start, against 34 for the bands.
The gain falls exactly 3 dB per entry above the knee, which confirms the
3 dB grid from −90 dB.

| Detector level | Gain | Output |
|---|---|---|
| −90 to −18 dB | +9.9 to +10.0 dB | input + 10 dB |
| −15 dB | +8.6 dB | −6.4 dB |
| −12 dB to +24 dB | 3 dB less per step | **held at −6.4 dB** |

So it is a brickwall limiter with 10 dB of make-up gain: 29 ms hold,
≈119 dB/s decay, the same in both programs. The last six entries cover
+27 to +42 dB, which the DSP's 5.23 format (maximum about +24 dB) cannot
reach. Their different values have no effect. Levels are relative to the
detector's digital full scale, not to a listening level.

**Resulting responses (model).** The decoder combines the main chain with
the band stages at a settled detector level. "Quiet" uses each table's
low-level gain, "loud" its gain at 0 dB. dB relative to 1 kHz:

| Hz | 30 | 40 | 50 | 63 | 80 | 100 | 125 | 160 | 200 |
|---|---|---|---|---|---|---|---|---|---|
| `DSP20E` quiet | −9 | −2 | +4 | +7 | +7 | +5 | +1 | −2 | −1 |
| `DSP20E` loud | −21 | −23 | −51 | −20 | −21 | −26 | −18 | −14 | −9 |
| `DSP21E` quiet | −22 | −22 | −24 | −14 | −6 | −1 | 0 | −2 | −7 |
| `DSP21E` loud | −24 | −25 | −29 | −21 | −17 | −20 | −20 | −10 | −6 |

So in stereo the A100 has a lifted bass down to about 40 Hz at low levels.
As the bass bands get louder they are held back, which presumably
protects the woofer and the battery supply. The 2.1 program gives up
everything below about 80 Hz to the B100 (123 Hz low-pass with Bass
Boost) and keeps one dynamic band around 136 Hz.

These figures assume settled detectors, a band level equal to the table
input and the inferred mix. They leave out the broadband limiter and the
loudness contour. Timing, the detector's exact input and the acoustic
result were not verified.

**Parameter map.** Every DSP setting has one writer per program. The
controller calls the one for the active program. The writers go through
`0x3AE10` (I²C `0x70`, 4-byte words):

| Setting (log) | `DSP20E` words | `DSP21E` words | Writers |
|---|---|---|---|
| `tone` (status beep) | 9 | 9 | `0x389DC` / `0x38A50` |
| `ch`: input select (0 = Analog IN, 1 = serial input) | 41, 42 | 41, 42 | `0x37F34` / `0x38034` |
| `GainAdjust` by source: `BT` ×3.0 (+9.5 dB), `LINE` ×2.2 (+6.9 dB), other ×1.0 | 51, 52 | 51, 52 | `0x35EB8` / `0x35F74` |
| `GainAdjust` dB: one-hot select of 0, 10 or 20.5 dB | 60–62 | 60–62 | `0x3511C` / `0x34CD4` |
| `delay` (samples: 912 normally, 0 for radio audio) | 63 | 63 | `0x37FB4` / `0x380B4` |
| `LR` / `RL` | 65, 66 | 65, 66 | `0x36478` / `0x36F60` |
| `Stereo` / `Mono` | 67, 68 | 67, 68 | `0x36E28` / `0x36EC4` |
| `Volume dB` | 8, 136, 139–142 | 8, 131, 134–137 | `0x2E76C` / `0x2E9C8` |
| `loudness` | 137, 138 | 132, 133 | `0x37D20` / `0x37DA8` |
| `Mute` | 386 (last word) | 293 (last word) | `0x3870C` / `0x38784` |

Each setter has a dispatcher (`0x3C0FC` delay, `0x3C544` channel,
`0x3A97C` volume, `0x3CD44`/`0x3CD64` GainAdjust and others) that picks the
writer from the active mode. The test program `DSPTE` has its own small
map: channel at words 11 and 12 (`0x3832C`), delay at word 22 (`0x387FC`,
up to 3840 samples) and volume at word 24 with word 23 as the ramp
(`0x34B14`). Its volume is linear in decibels between two stored limits.

**GainAdjust** is two separate controls:

- **Per source (words 51, 52).** `0x3B254` checks the current source.
  Bluetooth (source 19) gets ×3.0 (+9.5 dB). Analog IN (source 25) gets
  ×2.2 (+6.9 dB), but only with **Aux-In trigger High Sensitivity** on
  (the flag at `0x20001748` that `auxhs` sets). Every other case gets
  ×1.0. That matches the Studioart app's description of the setting,
  "Boosts the analog input signal": it is a +6.9 dB digital gain on the
  line input. The network command uses the same flag. The binary handler
  sends set `0x0243` to the `auxhs` setter (`0x392DC`) and answers get
  `0x0241` from its getter (`0x3D898`). The boost does **not** change
  when the Aux-In trigger fires. The trigger's level detector taps the
  Analog IN pair before this gain (see
  [Analog IN detection](#a100-dsp-chip-and-programs) above).
- **Extra makeup (words 60–62).** These three words select one of three
  paths (0, 10 or 20.5 dB). Any source change resets the choice to 0 dB
  (`0x2F760`). Only source 30 selects 10 dB, or 20.5 dB when a byte of
  the partner record (`0x20001BBC`) is 2 (`0x2B098`). Source 30 is audio
  received over the Kleernet radio (see the input table below). The chief
  sends its feed at −10 dB, so the +10 dB makeup restores unity. Why
  type 2 gets 20.5 dB was not traced.

The delay word's stored default is 912 / 2^23, which confirms that `delay`
counts samples (19 ms at 48 kHz). **Volume** is split over two gain words
(140 and 142 in `DSP20E`), with 139 and 141 written as `0x00001000`
(probably ramp steps). Word 136 is a third gain, 1.0 in most branches.
Word 8 is set to 0 or 1.0 depending on the branch, probably a path switch. The
split points are −10 dB without Loudness, and −70, −20 and −10 dB with it.
That is the same idea as the B100's loudness split, but with different
thresholds. Beyond this table, the DSP program contents were not decoded.
The coefficients stay in the private firmware dump.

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
modes. Neither transition logged `DSP20E tone`. Later controller analysis
and a listening test identified it as the status beep generator.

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
sound settings.** The `DSP20E tone:0` startup message disables the beep.
We have not traced the group 3 replies (`0x2F`–`0x64`) that the app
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
6, 0 and 0 during the first successful cycle. A later test with a paired
B100 identified the two fields as crossover and phase.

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

### Paired B100 controls

On 2026-12-20 the chief A100 V44 reported both its second A100 and a
B100 V15/3 in `paired[]`. Studioart exposed Gain, Phase and Bass Boost
on the B100 gear page. Changing each control separately during AirPlay
playback identified the two USB messages both called `D83 B100 cross`.
The [wire capture](PROTOCOL.md#paired-b100-settings) distinguishes the
crossover code from phase. The original settings were restored.

| Studioart | Group 3 set | Controller RAM | Kleernet type 1 subcommand |
|---|---|---|---|
| Gain | `0x08` | `0x20001B79` | `0x08` |
| Phase | `0x0E` | `0x20001B78` | `0x06` |
| Bass Boost | `0x12` | flag `0x20001749`, crossover `0x20001B77` | `0x05` |
| Direct crossover (outside Studioart) | `0x0B` | `0x20001B77` | `0x05` |

**Why pairing matters.** The V44 ASCII handler at `0x208A2` and binary
handler at `0x22AF2` both call the flag setter `0x39344`. The earlier
analysis missed an indirect read. In the B100 path at `0x2B13A`, the
controller checks the byte at `0x20001B74` and calls `0x3D8A8` to read
the flag at `0x20001324 + 0x425`. When the mode changes, `0x2B22C`–`0x2B240`
selects 70 for mode 1 and 14 otherwise, stores the crossover and calls
`0x31DD0` with subcommand 5. The builders at `0x31E68`, `0x31E8C` and
`0x31EB2` copy nine ID bytes followed by crossover, phase or gain respectively.
The radio layout is firmware-derived. USB logged the cross and mute messages.

Both paired status and an independent crossover read showed **14 → 70 → 14**
when toggling Bass Boost on and off. These are raw codes. The manual's
52 Hz and 120 Hz are nominal frequencies. The [B100 manual, p. 4](https://support-revox.de/download/167/studioart-b100-english/843/en-studioart-b100_v1-4-2.pdf#page=4)
specifies 40–200 Hz for the **line input** knob. It has no function in
wireless mode. The B100 firmware converts every code to hertz with one
formula. See [B100 firmware (V15)](#b100-firmware-v15).

**Direct crossover (live, 2026-12-20).** The [TCP test](PROTOCOL.md#direct-b100-crossover)
set 15, then 42, then restored 14 with Bass Boost off throughout. Each
write logged `ID:030b` and `D83 B100 cross` over USB. V44 parses the
JSON value at `0x22D94` and stores it at `0x20001B77` if it is in 0–100.
At `0x22DA2` it builds reply `0x030A` and then calls `0x31DD0` with
subcommand 5. Even a rejected value takes the reply path, so check the
returned value. This changes the B100 crossover code. The test did not
establish a corresponding change to the A100's own high-pass filter.

**Why a custom crossover can change on reconnect.** The B100 saves
the code, but the A100 decides what to send when the link comes back.

1. B100 V15 sends a full info report on radio events `? A3 02` and
   `? A4 02` (`0x08006944`, `0x08006976`) and on a type-1 info request.
2. A100 V44 requests info at `0x2B406` and retries at `0x2B3D4` while the
   B100 is present and info is missing. On accepting a report it copies
   the crossover, phase and gain into RAM at `0x2A956`–`0x2A968`.
3. At `0x2A9E4`–`0x2A9FC` it immediately replaces the crossover with
   **70 for DSP mode 1, 14 otherwise** and sends subcommand 5. This
   happens even if the mode has stayed the same. It keeps phase. It
   sends a gain correction of zero only if the magnitude exceeds 12.

An ordinary settings acknowledgement lacks the full report and skips
this path. V44 compares the **whole presence mask** at `0x2B33C`, then
checks the B100 bit at `0x2B378`. In the [dual partner replay](CONTROLLER_REQUIREMENTS.md#dual-partner-replay),
losing just the A100 changed the mask from `09` to `01`. V44 sent
`10 03 0F 01 01`, logged `B100:crossover 42` from the simulated sub,
then sent `10 0D 0F 01 05` + ID + `46` (70 decimal) with boost on.
The B100 stayed connected and V44 did not reload its own DSP. A live
relink remains untested.

**Where the crossover frequency is decided (static, 2026-12-20).** The
A100 side passes the code through unchanged:

- **A100 controller.** The radio builders at `0x31E68` (crossover),
  `0x31E8C` (phase) and `0x31EB2` (gain) copy the stored byte unchanged into
  payload offset 14. Crossover and phase are stored as received, so the
  B100 receives the 0–100 code itself. Gain is converted to signed decibels
  when it is stored (see the B100 gain paragraph below).
- **Kleernet module firmware.** The A100 image embeds the radio's own
  firmware at `0x2A6C` (100 272 bytes, header
  `DARR83_CU-MU_BOOTLOADER_7674_01.00.22`, `library 0.48`, 8051 code). The
  shell's `D83 download` routine (`0x32A30`) flashes it to the module in
  256-byte chunks. It holds a bootloader plus separate chief (CU) and
  partner (MU) applications ([D83 radio](D83_RADIO.md#layout)).
  A scan for monotonic tables of 14 or more 8-, 16- or 32-bit values found
  none, so the module passes the settings on without filtering.
- **S100 controller, Studioart app, update server.** The S100 has its
  own [two crossover presets](#s100-control-of-the-b100). The app has
  phase and gain functions but no crossover control.
  The update manifests list no B100 image.

The conversion happens in the B100's own MCU. Its firmware ships inside
Revox's Windows B100 updater, and the [next section](#b100-firmware-v15)
decodes it: **f = round(40 Hz × 1.0162^code)**. Code 14 (Bass Boost off)
gives 50 Hz and code 70 (Bass Boost on) gives 123 Hz. That matches the
manual's nominal 52 Hz and 120 Hz.

**Other B100 settings in the A100 firmware.**

- **Info block.** When a B100 links, it reports its radio version
  (`B100:D83 ver`), MCU version (`B100:MCU ver`), crossover, phase, gain, ID
  and name. These fill the B100 entry in `paired[]`.
- **Volume and Loudness follow the A100.** The type-1 mute and unmute
  messages (subs 3 and 4, builder `0x31E40`) carry the A100's **Loudness**
  setting in byte 5 (getter `0x3DB30`, the same one that `set loudness`
  at `0x39B88` reports back) and its current volume in byte 6. Byte 7 is
  the A100's [DSP program mode](#a100-dsp-chip-and-programs) (0 stereo,
  1 2.1, 2 test), which the B100 ignores. See
  [what the B100 does with them](#b100-firmware-v15).
- **Service shell.** `D83 set-sub` writes the same structure (`0x20001B58`):
  "volume" at +`0x1E`, crossover at +`0x1F`, phase at +`0x20` and a fourth
  value at +`0x1D`. It rejects values of 64 and above. The network path
  accepts crossover up to 100, so the shell's 0–63 is a separate, older
  limit. `setB100name` renames the B100 (type-1 sub 7). `subinfo`,
  `get-sub` and `subclearcoco` inspect or clear the linked sub.
- **Distance (delay)** is an S100 setting. See the [S100 commands](PROTOCOL.md#s100-partner-settings).
- **Factory test mode** calls `0x3C04C` on entry (`0x2D45C`). It sends
  crossover 100 (200 Hz), phase 0 and radio gain 6 (+6 dB). This last
  value is already in sign and magnitude. The app's neutral 6 would
  translate to radio gain 0. Entering test mode can change saved settings.

### B100 firmware (V15)

Revox's B100 updater for Windows (V15) is a PyInstaller-packed Python 2.7
program. It carries the subwoofer's MCU image as a 46 120-byte file. It was
extracted statically and never run. Firmware and dumps stay private.

**Updater protocol.** The updater talks to the B100's Micro-USB service
port at 115200 baud:

1. It sends `?` and waits for `Description` (the shell's help text).
2. It waits for `Detect: 1`, which the B100 prints while the Pairing button
   is held.
3. It sends `reboot`, answers the bootloader's `Download` prompt with `1`,
   waits for `CCC` and sends the image by YMODEM (1 KiB blocks, CRC-16).
4. It sends `3` and expects `Version: V15`.

Do not repeat this without a reason. It reflashes the subwoofer.

**Hardware.** The image is Cortex-M0 code linked at `0x08004000`, behind a
16 KiB bootloader. GPIO ports at `0x48000000` point to an STM32F0-class
MCU. The DSP uses 7-bit I²C address `0x34` (write byte `0x68`).
Coefficients go through registers
`0x0810`–`0x0814` (data), `0x0815`–`0x0819` (address) and `0x081C` (core
control, value `0x003C`). Those are the safeload registers of an Analog
Devices **ADAU1701** SigmaDSP. The parameters are 5.23 fixed point (1.0 =
`0x00800000`). This identification is inferred from the register map. The
chip was not seen.

**Two signal paths.** Each path has its own DSP parameters:

| Setting | Wireless (D83) path | Line-input (AUX) path | Source of the value |
|---|---|---|---|
| Crossover | biquads at `0x37` and `0x3D` | biquads at `0x16` and `0x1C` | partner message / Frequency knob |
| Phase | all-pass `0x47`, selector `0x4A` | all-pass `0x33`, selector `0x3C` | partner message / Phase knob |
| Volume | `0x57`, loudness path `0x52`, switch `0x54`/`0x55` | `0x44` (plus `0x45`) | A100 volume / Volume knob |
| Gain trim | `0x59` | — | partner message |

The knobs act only on the AUX path. That is why they do nothing in
wireless mode. The [DSP program trace](#b100-sigmadsp-program) follows
both paths through the mixer and output processing.

**Crossover.** The handlers at `0x08006044` (wireless) and `0x08005D7C`
(knob) clamp the code to 0–100 and call the coefficient generator at
`0x0800A16C`:

- f = floor(40.0 × 1.0162^code + 0.5) Hz
- K = tan(π f / 48000), Q = 0.707
- b0 = b2 = K² / (1 + K/Q + K²), b1 = 2 b0
- a1 = 2 (K² − 1) / (1 + K/Q + K²), a2 = (1 − K/Q + K²) / (1 + K/Q + K²)

This is a 2nd-order Butterworth low-pass at 48 kHz. The same five
coefficients are written to both biquads of the path. The DSP program
connects them in series, giving a 24 dB/octave Linkwitz–Riley low-pass,
about −6 dB at f for the crossover alone. The base 1.0162 is
5^(1/100) rounded, so 0–100 spans 40–200 Hz on a logarithmic scale.

| Code | 0 | 10 | 14 | 25 | 42 | 50 | 70 | 75 | 90 | 100 |
|---|---|---|---|---|---|---|---|---|---|---|
| Hz | 40 | 47 | 50 | 60 | 79 | 89 | 123 | 134 | 170 | 200 |

The knob is read by the ADC and averaged over 10 samples. Changes under 13
counts are ignored. The 12-bit reading becomes one of 64 steps and then
code = step × 100 / 64. So the knob covers codes 0–98, or 40–193 Hz.

**Phase.** The handlers at `0x08006130` (wireless) and `0x08005E68` (knob)
move the applied value towards the target in steps of 2 per call. That
avoids clicks. Code 0 selects the direct path (selector 0). Codes 1–99
select a first-order all-pass (selector 1). Its coefficient comes from
`0x0800A2B0`:

- x = 0.014 × code + 0.0873 (radians, offset ≈ π/36)
- p = exp(−2π × f × tan(x) / 48000), with f from the crossover formula

The all-pass is tied to the current crossover frequency f. Its phase shift
at f is about 2x: 12° at code 1, 50° at 25, 90° at 50, 130° at 75 and 169°
at 99. The app's linear 1.8° per step agrees at the midpoint and within
about 5° at 25 and 75. The sign convention of the DSP cell is inferred.
On the knob path, code 100 selects a plain polarity inversion (selector 2,
180°). The wireless path checks for 180 instead but clamps to 100 first,
so it never inverts. Code 100 there uses the all-pass, about 170°.
Changing wireless crossover sets a flag at `0x20000179` (`0x080060F0`).
The main loop calls the phase handler at `0x0800A770`. The flag forces
it to refresh the filter even if the phase code is unchanged, then it
clears the flag at `0x08006206`. No second phase command is needed.

**Gain.** The routine at `0x08008D88` reads the byte as sign and
magnitude: bit 7 is the sign and the low 7 bits are decibels. A magnitude
above 12 is applied as 0 dB. The routine saves the original byte before
this check. The power-on path clears invalid magnitudes at `0x08008144`.
The routine writes
10^(dB/20) × 0.17 to `0x59` and logs `D83 Gain:%f`. The A100 converts
Studioart's 0–12 before storing it. Its group 3 `0x0308` handler
(`0x22CEC`) stores 6–12 as +0…+6 and 0–5 as `0x80` | (6 − value), i.e.
−6…−1 dB in sign and magnitude. So the app's −6 to +6 dB is what the B100
applies, on top of the fixed ×0.17. An earlier version of this section
said the A100 forwarded 0–12 unchanged. That was wrong.

**Volume.** Both volume handlers use a 101-entry table at `0x0800EBB0`.
For nonzero volume v the nominal level is 50·log10(v/100) dB, equivalent
to amplitude (v/100)^2.5. Volume 50 gives −15.05 dB, volume 10 gives
−50 dB and volume 0 mutes. The A100 sends its [Loudness](#a100-tone-and-bass-controls)
setting in byte 5 of mute and unmute messages. The B100 stores it at
`0x20000304` and uses it to [split the attenuation](#b100-loudness).

**Bass Boost** does not exist in the B100. The A100 switches the crossover
code between 14 and 70 (50 Hz and 123 Hz).

**Partner messages as the B100 sees them.** The parser at `0x08006844`
reads the radio's buffer. Offsets below count from the `0x0F` byte, so the
A100's "byte 5" is offset 3 here.

| Message | B100 action |
|---|---|
| `?` `0xA1` 1 / 2 | Logs `D83 MU` / `D83 CU` (radio role) |
| `?` `0xA2` *v* | Stores and logs the radio version (`D83 software Version: V%d`) |
| `?` `0xA3`, `0xA4` | Pairing and link state. They update a link byte, switch the mute and call `0x080058E8` |
| `0x0F 0x01 0x01` | Info request. Calls the reply builder at `0x080058E8` |
| `0x0F 0x01 0x02` + ID | `remove link`: if the ID matches, the B100 forgets the pairing |
| `0x0F 0x01 0x03` / `0x04` | Mute or unmute the wireless path (DSP word `0x42`). Offset 3 → loudness flag, offset 4 → volume (ignored above 100) |
| `0x0F 0x01 0x05` + ID + *v* | Crossover code (rejected above 100), saved |
| `0x0F 0x01 0x06` + ID + *v* | Phase code (rejected above 100), saved |
| `0x0F 0x01 0x07` + ID + name | Stores a 12-byte name and saves it |
| `0x0F 0x01 0x08` + ID + *v* | Gain byte, saved |
| `0x0F 0x10` *type* · *cross* *phase* *gain* | Sync frame with master type (1 or 2), crossover, phase and gain. [S100 builder](#s100-control-of-the-b100) sends type 2 |

The ID-carrying messages compare 9 bytes at offset 3 with the stored
partner before acting. That matches the A100 builders, which put the
B100's ID before the value.

**Replies.** The builder at `0x080058E8` prefixes the payload with
`0x10` and a length. Counting from `0x0F` as above, the 29-byte info
payload starts with `0F 01 01`, then MCU version (+3), radio version
(+4), crossover (+5), target phase (+6), signed-magnitude gain (+7),
ID (+8…16) and name (+17…28). Subcommands 2–8 return only the three
header bytes and nine-byte ID. Even a rejected crossover above 100
branches through `0x08006AAE` to this short reply. It proves neither
the applied value nor successful storage.

**Saved settings.** V15 calls the block EEPROM in its log. It copies 11
32-bit words from flash `0x0800FC00` to RAM `0x200002E0` at startup
(`0x08006D00`). The save routine at `0x08006D70` calls `0x08006FC4` to
erase one page and program all 44 bytes. The direct crossover handler
calls it at `0x080060E8` even for a repeated value. Avoid periodic writes.

| Byte offset (decimal) | Contents |
|---|---|
| 0, 1 | AUX and wireless volume |
| 2, 3 | AUX and wireless crossover |
| 4, 5 | AUX and wireless phase targets |
| 7 | Validity marker `0x3F`. If missing, `0x08006C98` seeds wireless crossover 69 (121 Hz). A valid record with crossover above 100 falls back to 70 instead. |
| 8–23 | Name buffer. The radio carries the first 12 bytes |
| 24–32 | Nine-byte ID |
| 36, 37 | Loudness flag and gain. Initialization clears the in-memory flag at `0x0800868A` |
| 40–43 | Counter incremented on repeated short radio reads at `0x080068B6` |

**Other behaviour.**

- **Master type.** Partner messages carry 1 or 2, matching the shell help
  `mastertype value(1:A100;2:S100)`. On a change, the B100 writes 0 (A100)
  or 1 (S100) straight to DSP word `0x1B`, which controls the
  [wireless input gain selector](#b100-sigmadsp-program).
- **Power.** `ac plug` and `ac unplug` come from a mains-sense input on
  port B. The B100 has its own **600-second** idle timer, independent
  of the A100 sleep timer. Initialization stores 75 × 8 at `0x200001C8`
  (`0x08008678`). Each millisecond, `0x08007F60` clears the idle counter
  if the radio link byte equals 1 or PB10 is high. Otherwise it counts
  towards the timeout. The power check at `0x08005640` compares the
  counter with seconds × 1000. A linked sub can therefore stay awake
  during silence. The service override is in RAM and initialization
  restores 600, including on the wake path at `0x0800567C`.
- **Boot defaults.** At power-on the B100 reapplies its saved volume, gain
  and crossover. A stored gain magnitude above 12 becomes 0 and a stored
  crossover above 100 becomes 70.

**Service shell.** The updater looks for the Micro-USB port's `?` output.
The six volume, phase and crossover handlers and `STDTIME` read up to
two hex digits (`0x08005580`), then compute 10 × high nibble + low nibble.
For example, `42` means 42, while `0x2A` gives 30. This conversion is
specific to these shell handlers. The radio carries plain bytes.

| Command | Help text | Note |
|---|---|---|
| `?`, `HELP` | Print this message | |
| `D83CROSSOVER`, `D83PHASE`, `D83VOLUME` | Set D83 … 0–100 | wireless path |
| `AUXCROSSOVER`, `AUXPHASE`, `AUXVOLUME` | Set AUX … 0–100 | line-input path |
| `D83STATE` | 0/1 | Closes or opens the radio |
| `STDTIME` | Set auto power off time (max ff, 1 s) | `0x0800BCAC` checks against 200 after conversion. Even `ff` gives only 165 seconds. Zero meets the off threshold immediately |
| `MCUVER`, `D83VER` | Get MCU / D83 version | |
| `D83PAIR` | Set D83 pair | changes pairing |
| `D83LOG` | D83 log output | |
| `getvalue` | Serial, name and D83 error count | Controller RAM |
| `setvalue` | Serial or name | Saves to flash |
| `MCU`, `D83` | Shared handler for settings and logging | Even `getvalue` here can save a replacement name |
| `cmd` | `volumedb`, `D83_Gain`, `mastertype` | Changes processing |
| `SETDSP` | DSP parameter safeload | Write only, **do not use** |
| `RST` | Set factory rst | **destructive** |
| `reboot` | reboot device | enters the bootloader path |

None of these commands was run during this analysis.

#### B100 service port and DSP readback

**No DSP readback path was found through the stock V15 service shell.**
The application receives serial lines and dispatches them through the
same table printed by `?` and `HELP`. The updater uses this shell for
identification before switching to the separate bootloader.

Reproduce the command list offline from the extracted application.
The [decoder](../tools/b100_dsp.py) checks the image hash, compares the
two table pointers and prints handler addresses with the Thumb bit cleared.

```sh
python3 tools/b100_dsp.py fw/b100/B100_V15_firmware.bin --service
```

**From the serial port to the handler**

1. The setup at `0x08008B06` selects PA2/PA3 and loads 225 × 512 =
   115200 baud. Vector 44 points to `0x08008BB4`. IRQ 28, base
   `0x40004400` and receive offset `0x24` match USART2 in
   [ST's STM32F030x8 register definitions](https://github.com/STMicroelectronics/cmsis-device-f0/blob/master/Include/stm32f030x8.h).
   The exact MCU variant is unconfirmed.
2. The interrupt reads a byte via `0x08008D78` and enqueues it via
   `0x08006E62` using the queue at `0x200001D0`. The main loop calls
   `0x080057A8` at `0x0800A774`. Both direct calls to the queue reader
   `0x08006E34` are in this line parser. It echoes bytes, handles
   backspace and dispatches a nonempty line on CR or LF.
3. The dispatcher at `0x08005474` and help printer at `0x08007318`
   load `0x0800C668` from literals at `0x08005540` and `0x080073B8`.
   Both walk 12-byte entries (command, help and Thumb handler pointers)
   until the null handler at entry 23. The dispatcher calls the selected
   handler at `0x08005518`. An unknown command leads to a diagnostic.
   The 22 entries include two aliases, giving 20 distinct handlers.

**What the responses mean**

- `MCUVER` at `0x0800C3A8` formats the byte at `0x0800C664` (15).
  It identifies the application build. It does not query the DSP.
- Standalone `getvalue` at `0x0800C4F0` prints fields at offsets 24, 8
  and 40 from RAM base `0x200002E0`. It never queries the DSP.
- `MCU getvalue` and `D83 getvalue` reach `0x0800C21C` via `0x0800C128`.
  They print wireless volume, crossover, target phase, Loudness and
  identity from RAM. At `0x0800C24A` the handler checks the first name
  byte for printable ASCII and requires a zero at name byte 11.
  If either check fails it replaces the name with `B100 Sub` via
  `0x080056E4` and calls the flash save routine at `0x08006D70`.
- `SETDSP` at `0x0800C41C` calls `0x08006724` → `0x08008414` for
  safeload writes. The first parsed byte selects a parameter. The
  safeload routine stages up to five words and triggers the transfer
  even when the word count is zero. An address alone is unsafe as a
  read probe. The handler prints `Setup OK!` at `0x0800C4AA` without
  checking the transfer status or reading a result.
  The bus routine `0x080075C8` sends the byte `0x68`, a two-byte
  subaddress and payload. The only input here is acknowledgement.
  The DSP byte sender at `0x08007564` clocks bit 7 first. It toggles
  PB13 for clock and PB14 for data, inferred from the
  [STM32F0 GPIOB map](https://www.st.com/resource/en/reference_manual/rm0360-stm32f0xxx-arm-based-mcus-stmicroelectronics.pdf#page=40).
  The separate receive routine at `0x08007628` uses PB4/PB5. Its
  callers in `0x0800B83C` read D83 radio messages on the other bus,
  using wire bytes `0x80` and `0x81` and subaddress `0x3E`.

The [ADAU1701 capture registers](https://www.analog.com/media/en/technical-documentation/data-sheets/adau1701.pdf#page=38)
at `0x081A` and `0x081B` can sample selected internal signals. Reading
them requires a DSP bus read after selecting a program step and core
register. A passive trace of controller writes can verify parameters
but cannot supply these internal values. The bootloader and physical
board connections were outside this check.

**Controller cross-check.** In the V15 application all four direct
calls to the DSP byte sender come from the writer at `0x080075C8`.
The loader's wrapper at `0x080083C8` also reaches this writer through
`0x080066AC`. It always starts with wire byte `0x68` (7-bit address
`0x34`, write). No instruction in the V15 DSP program uses the A100's
`D1FFB` identifier described below.

**A100 V44 has a different mechanism.** The stereo limiter repeats
the AUX detector's `D1FFB / 0200` pattern three times. DSP20E PC
644/646 follow unity loads of D8DB/D8DC, the high and low index words.
PC 657 follows a load of D8D9, the gain. These are candidate telemetry
slots P190–192 (decimal). DSP21E PC 626/628/639 use P185–187.
All six parameter slots start at zero. The only direct calls found to
the controller's DSP reader at `0x3D928` request four bytes from P53
or factory P21 for [Analog IN detection](#a100-dsp-chip-and-programs).
No route from the A100 service port to these limiter values or to
the B100 capture registers was identified.

#### Recovering the B100 envelope digitally

The [ADAU1701 data sheet, tables 27–28 and 44](https://www.analog.com/media/en/technical-documentation/data-sheets/adau1701.pdf#page=38)
describes two independent traps. Each takes a two-byte selector
`(program_counter << 2) | register` and returns three bytes of signed
5.19 data. Register 0/1 selects multiplier X/Y, 2 the MAC output and
3 accumulator feedback. A data RAM address such as DC9 cannot be used
as a selector. [ADI's readback example](https://ez.analog.com/dsp/sigmadsp/f/q-a/64734/adau1701-how-to-use-the-data-capture-registers/170947)
uses compiler trap metadata. The V15 package lacks that mapping.
Operand routing and pipeline timing still need independent validation.

**Candidate observation points.** The level and fraction both pass
through multiplier inputs. Check the operand feeding the index multiply
and the latched fraction used in gain interpolation. The PCs below
identify instructions in the image. They are unverified as trap counts.

| Detector | Level × raw 32 | Index and fraction stores | Fraction load and multiply |
|---|---|---|---|
| Broadband | PC 477, DC9 | PC 479–480, DD0/DD1 | PC 488–489, DD1 |
| 33 Hz | PC 531, DDF | PC 533–534, DE6/DE7 | PC 542–543, DE7 |

Assume the low word holds the 5.23 interpolation fraction used by
the model. For raw envelope L, the two 5.19 readings then satisfy
`A = L >> 4` and `B = ((32 × L) mod 2²³) >> 4`. B carries the lowest
18 bits of L shifted left once. Bits 4…1 restore the four bits lost
in A. The other 14 overlapping bits must agree, and B must be even.
These checks can reject some mismatched readings. They cannot guarantee
that two reads came from the same peak. Use a stable hold before decay,
since a release step can itself introduce low bits.

**Offline test.** At default settings a −3.07 dBFS single-sample
wireless impulse produces a modeled broadband peak magnitude of 425
raw counts. All five candidates hold the values below from samples
328 through 2648 (about 48 ms) for both store rounding and both
retrigger options. The simulator writes a CSV only.

```sh
python3 tools/b100_sim.py --fixed --stimulus impulse --db -3.07 --seconds 0.06 --csv impulse.csv
python3 tools/b100_readback.py 23963 242554
```

| Log model | wide_level_q19 | wide_fraction_q19 | Recovered 5.23 word |
|---|---:|---:|---:|
| ideal | 23963 | 242554 | 383421 |
| q46 | 23963 | 242550 | 383419 |
| q32 | 16384 | 0 | 262144 |
| frac14 | 23963 | 242528 | 383408 |
| linear | 22578 | 198212 | 361250 |

The [offline decoder](../tools/b100_readback.py) accepts decimal or
`0x` counts and searches all possible 5.23 input magnitudes for each
[log candidate](#b100-logarithm-instruction). Each pair above matches
only one candidate. For q32, inputs 363–443 all fit. The other four
each require 425. An odd recovered peak before decay would rule out
always clearing the lowest bit, assuming the fraction layout is correct.
The decoder reports the minimum fractional bits needed to represent
the observed row position exactly. Internal arithmetic may be wider.
One match cannot establish the log algorithm across its entire range.
These are simulated predictions. No capture selectors were written.

### B100 SigmaDSP program

V15 loads **one program**. The master type selects between two wireless
input gains upstream of a shared filter chain. The crossover is a
separate control. These are digital settings inferred from firmware.
The wireless source level, amplifier and driver also affect output.

Run the [offline decoder](../tools/b100_dsp.py) against the extracted
MCU file. Omit `--trace` for just the biquads, gain paths and volume split.

```sh
python3 tools/b100_dsp.py fw/b100/B100_V15_firmware.bin --trace
```

The loader at `0x0800A5A8` sends 5120 bytes from `0x0800C798` to DSP
address `0x0400`, then 4096 bytes from `0x0800DB98` to address 0.
This matches the [ADAU1701 RAM map, p. 30](https://www.analog.com/static/imported-files/data_sheets/ADAU1701.pdf#page=30).
PC counts 40-bit words from zero in decimal. D and P are hexadecimal
data and parameter indices. The last output write is at PC 559. The
remaining 464 words are padding. The boot coefficients give 200 Hz for
all four crossover sections before the MCU applies runtime settings.

**Decoding method.** The [core instruction set is unpublished](https://ez.analog.com/dsp/sigmadsp/f/q-a/66518/adau1701-core-instruction-set).
For this program, splitting a big-endian word into 13, 11 and 16 bits
exposes a data index, an operand and an operation pattern. Operands
`0x200 + n` line up with MCU writes to P[n]. The decoder recognizes
11 sections by their repeated operation sequence, two feedback pairs,
three consecutive input samples and output stores. It leaves unfamiliar
operations as numbers. The series connections follow matching data
indices, even where instructions for the other path intervene.

| Stage | AUX | Wireless |
|---|---|---|
| Average two inputs | PC 8–11, P00 → D06 | PC 12–15, P01 → D04 |
| Master gain | — | PC 53–57 and 69–124, P14/P15 selected via P1B → D3F |
| First-order high-pass, ~42.7 Hz | PC 16–22, P02 → D0B | PC 136–142, P21 → D44 |
| ~33 Hz cut, −3.5 dB | P05 → D0E | P24 → D47 |
| ~33 Hz boost, +3 dB | P0A → D14 | P29 → D4D |
| ~58 Hz cut, −1.8 dB | P0F → D1A | P2E → D53 |
| Crossover stage 1 | PC 59–68, P16 → D22 | PC 182–191, P37 → D5E |
| Crossover stage 2 | PC 126–135, P1C reads D22 → D3A | PC 251–260, P3D reads D5E → D78 |
| Phase and level | Phase selector → D62, volume → D81 | Mute → D89, phase selector → D8E, Loudness, polarity, volume and gain → DC6 |

The two 33 Hz sections have different bandwidths (pole Q ≈ 2.44 and
1.25), so they do more than cancel. The 58 Hz section has pole Q ≈ 0.57.
The AUX and wireless paths differ slightly in the first 33 Hz section.
The two master types both use the same wireless sections.

**A100 versus S100.** At PC 69, P1B feeds a selector with the same
indexed-read pattern as the phase selectors. PC 71–74 place P15 × D04
in D26 and P14 × D04 in D27. PC 110 and 118 read from base D26. With
the direct-first indexing seen in the phase paths, the likely mapping is

| Master | P1B | Inferred input | Digital gain | Crossover presets |
|---|---|---|---|---|
| A100 V44 | 0 | D26 via P15 | ×1.620 (+4.19 dB) | 50 / 123 Hz |
| S100 mcuV3200 | 1 | D27 via P14 | ×7.499 (+17.50 dB) | 46 / 103 Hz |

The coefficients differ by 13.31 dB. The selector order is inferred.
The difference may compensate for different input levels. It does not
predict a 13.31 dB difference in listening level. The B100 initializes
master type 1 at `0x08005458` and updates it at `0x080069DC`.

**Shared output.** PC 447–450 sum AUX × P5A (+18 dB) and wireless × P5B
(unity) into DC7. Two similar level-dependent blocks use 33-entry tables
P5C–P7C and P84–PA4. The first scales DC7 to DD6. Between them PC 495–504
extract a ~33 Hz band (P7F, Q ≈ 3.49) into DD9. PC 549–553 combine
`DD6 − DD9 + DDD`, where DDD is the second block's scaled band. Thus
the second block replaces just that band. PC 554–559 send opposite
polarities to two outputs. Their physical wiring is unknown.

#### B100 peak compression and 33 Hz protection

The second block **boosts quiet bass and limits strong peaks** around
33 Hz. This is consistent with reducing woofer excursion at high levels.
The firmware establishes a level-dependent EQ function. It cannot tell
us the driver's excursion, a safe input level or the designer's intent.
Both master types feed the same two blocks after the mixer.

```sh
python3 tools/b100_dsp.py fw/b100/B100_V15_firmware.bin --dynamics
```

**Identification.** PC 451–494 and 505–548 have the same 44 operation
fields. Their input, state and parameter addresses differ. Each reads
two adjacent table entries, interpolates a gain and multiplies its input
by that gain. The layout matches the [SigmaStudio mono peak block without post gain](https://wiki.analog.com/resources/tools-software/sigmastudio/toolbox/dynamicsprocessors/monopeaknogain).
The [33 linear gain values](https://ez.analog.com/dsp/sigmadsp/f/q-a/67112/calculate-compressor-gain-table)
are 5.23 numbers at 3 dB steps from −90 to +6 dB. The decoder uses
linear gain interpolation between those points. DSP rounding and the
precise detector indexing remain unverified.

| Feature | Broadband | 33 Hz band |
|---|---|---|
| Input → output | DC7 → DD6 | DD9 → DDD |
| Table and indexed reads | P5C–P7C, PC 483/485 | P84–PA4, PC 537/539 |
| Hold and decay | P7D/P7E, PC 471/466 | PA5/PA6, PC 525/520 |
| Low-level gain | +20.1 to +20.3 dB | +8.2 to +8.3 dB |
| Estimated knee | −19.98 dB, gradual | −14.18 dB, sharp |
| High-level output at table points | +0.42 dB | −5.93 dB |

**Level reference.** All levels are peak dB relative to digital unity
at the input or output of the named block. The band detector sees the
filtered **output** of the broadband stage. Neither knee is a speaker
volume setting. Internal processing can exceed unity. The table values
do not establish the final clipping level.

**Thresholds.** There is no separate threshold word. The decoder estimates
each knee by extending the line through the −90 and −60 dB output points
to the final output plateau. The broadband gain peaks at −33 dB input
and falls by 1.23 dB by −24 dB. Its output comes within 0.1 dB of the
plateau by −6 dB input. The band table is nearly linear through −15 dB
and reaches its plateau at −12 dB. The two tables below share an input
scale for comparison. Each column uses its own detector.

| Local input (dB) | Broadband gain | Broadband output | Band gain | Band output |
|---:|---:|---:|---:|---:|
| −30 | +20.26 | −9.74 | +8.26 | −21.74 |
| −21 | +17.88 | −3.12 | +8.26 | −12.74 |
| −15 | +14.14 | −0.86 | +8.25 | −6.75 |
| −12 | +11.77 | −0.23 | +6.07 | −5.93 |
| −6 | +6.35 | +0.35 | +0.07 | −5.93 |
| 0 | +0.42 | +0.42 | −5.93 | −5.93 |

**Timing.** Both blocks have a raw hold count of 2400 and decay word
273. At 48 kHz, the [peak timing equations](https://wiki.analog.com/resources/tools-software/sigmastudio/toolbox/dynamicsprocessors/peakrmscombonogain)
give 50 ms hold and 273 × 96 × 48000 / 2²³ ≈ 149.96 dB/s decay.
With no new peak, a 12 dB detector drop takes about 130 ms including
hold. The gain change depends on the local curve. The [peak detector](https://ez.analog.com/dsp/sigmadsp/f/q-a/519746/rms-and-peak-limiters-latency-look-ahead/382909)
is expected to react on the rising sample. No independent attack
parameter appears in either block. Exact retrigger behaviour is unknown.

**Band and recombination.** The filter at P7F–P83 peaks at 32.95 Hz.
Its half-power points are 28.57 and 38.01 Hz. Its poles give a 33.74 ms
ring-down time constant, separate from the detector hold. At a fixed
band gain g and complex band-pass response H, the output relative to
DD6 is `1 + (g − 1) H`. Unity gain cancels the subtraction exactly.
At band center H ≈ 1, so a steady tone reaches the band knee around
−34.5 dB at DC7, well before the broadband knee. At −45 dB at DC7,
the model gives −24.72 dB after the first stage and −16.46 dB after
the second. At −18 dB the corresponding levels are −1.80 and −5.81 dB.
Linear gain interpolation can put the result slightly above the plateau
between knots. These examples assume a settled peak. For transients and
multiple tones, use the [time-domain model](#b100-software-simulation).

#### B100 Loudness

The A100's flag switches between two wireless signals at PC 428–430.
The volume routine at `0x08006248` writes P54/P55 as 1/0 for direct D8E
and 0/1 for processed DBD. P56 then reverses polarity, P57 sets the main
level and P59 applies the gain trim. Volume zero clears both P57 and P52.

| Flag and volume | P57 main | P52 Loudness control |
|---|---|---|
| Off, 1–100 | Nominal | Zero amplitude, branch bypassed |
| On, 1–3 or 40–100 | Nominal | Unity |
| On, 4–39 | −20 dB | Nominal + 20 dB |

For example, at volume 10 the two controls are −20 and −30 dB. These
are control values. Adding them does not give the processed spectrum.
The MCU compares the table value with 30 inclusive and 80 exclusive.
The processed branch stays selected even outside that interval.

PC 353–373 smooth P52 and derive mixing weights. PC 374–401 feed the
same mono signal to two copies of a low-pass (×1.18, pole ≈20 Hz)
and a high-pass (×1.14, pole ≈16 kHz). The pole estimates use
−48000·ln(p)/(2π) for P51 and P4F. PC 402–427 mix each filtered sum
with the direct signal and average the two results using P53 = 0.5.
This resembles [SigmaStudio's low and high Loudness block](https://wiki.analog.com/resources/tools-software/sigmastudio/toolbox/adialgorithms/loudnesslowandhigh).
The exact weighting operations remain unresolved. The pole frequencies
alone cannot tell us the bass boost in dB.

#### B100 software simulation

The [Python simulator](../tools/b100_sim.py) runs the two digital input
paths and shared output sample by sample at 48 kHz. It reads the local
46,120-byte V15 image from `fw/b100/B100_V15_firmware.bin` or `--image`
and checks its SHA-256. It needs only the Python standard library.
It never plays audio or contacts a speaker.

```sh
python3 tools/b100_sim.py --csv burst.csv
python3 tools/b100_sim.py --volume 20 --loudness --wav loud.wav
python3 tools/b100_sim.py --master S100 --cross 59 --wireless music.wav --aux line.wav --events changes.json --tail 0.5 --wav mixed.wav
```

By default a 33 Hz sine rises from −41 to −1 dBFS at 250 ms and returns
at 550 ms in a one-second run. Use `--stimulus impulse`, `tone` or
`sweep` (10–300 Hz) for other tests. Either WAV input can run alone.
Supply mono or stereo 16/24/32-bit integer PCM at 48 kHz. The shorter
input continues with zeros. CSV includes both inputs, filter outputs,
detector levels in dB, linear gains and both output polarities. Only
the 24-bit mono WAV clips to PCM range. Output files must be new.

Controls start settled with empty audio histories. The default is A100,
crossover 14, phase 0, volume 60, trim 0 dB and Loudness off. AUX starts
at crossover 70, phase 0 and volume 50. Select master and crossover
independently. Phase and crossover take raw codes 0–100. For example,
`changes.json` can change settings before specific zero-based samples
while preserving the filter and detector histories.

```json
[
  {"sample": 12000, "volume": 20, "loudness": true},
  {"sample": 24000, "cross": 70, "phase": 50},
  {"sample": 36000, "muted": true}
]
```

**Model assumptions**

- The simulator uses the inferred master mapping and all-pass polarity
  above. It replaces crossover coefficients immediately and moves phase
  two codes every `--tick` samples (default 48, assumed 1 ms). Volume
  and mute use one-pole smoothing with P45/P58 and P43 respectively.
- Loudness is experimental. PC 353–373 suggest a smoothed P52 value
  `g` and an estimate `r` of its square root. The model updates
  `g += (P52 − g) / 4096` and `r += (g − r²) / 32` each sample, then
  mixes `g × input + r × (1 − g) × (low + high)`. The ROM constants
  and weight calculation are inferred. Use `--loudness --flat` to
  keep the volume split and smoothing while omitting the filtered term.
- Both peak detectors capture on the rising sample, retrigger their
  hold on equal or higher peaks and interpolate linear gain. The model
  uses floating-point audio by default and approximates 5.23 parameter rounding.
  Internal saturation, exact instruction timing, the amplifier and
  acoustic response remain unverified.

**V15 simulation results.** The default burst peaks at −4.38 dB relative
to digital unity and reaches −5.79 dB over 450–550 ms. At volume 20,
the estimated Loudness boost in that interval is 5.63 dB. In a separate
A100 run at volume 85 and crossover 70, adding an 80 Hz sine of peak
amplitude 0.8 to a 33 Hz sine of amplitude 0.04 reduced the 33 Hz output
from −20.13 to −23.20 dB. This compares one second of Fourier amplitudes
after 500 ms of warm-up. These are digital predictions only.

#### B100 fixed-point emulation

The [experimental integer backend](../tools/b100_fixed.py) runs the V15
Loudness mix and both detector timing sequences from the actual DSP words.
The surrounding filters, selectors and logarithm use equivalent equations
under the assumptions below. The MCU image contains the program and
parameters. It lacks the DSP's internal ROM and instruction definitions.
**Bit-exact agreement with silicon is unverified.**

```sh
python3 tools/b100_sim.py --fixed --csv baseline.csv
python3 tools/b100_sim.py --fixed --strict-peak --csv strict.csv
python3 tools/b100_sim.py --fixed --nearest --csv rounded.csv
python3 tools/b100_sim.py --fixed --volume 20 --loudness --csv contour.csv
```

In fixed mode `output` and `inverted` remain the internal signals.
`pcm` and `pcm_inverted` are signed integer port words. The CSV also
includes the estimated square root, filtered weight before any `--flat`
override, both remaining hold counters and cumulative data store overflows.

The `*_q19` columns predict the [capture format](#b100-service-port-and-dsp-readback).
Each is a signed integer with four low bits discarded from the 5.23
word. Divide by 524288 to recover its value. These are simultaneous
model snapshots, with no assumed hardware pipeline offset. The level
columns represent normalized log detector state before table lookup.
`output_q19` is sampled before the 24-bit output clipper.

| Candidate signal | V15 data word | Program use |
|---|---|---|
| Loudness control, root and weight | DA4, DB7, DA5 | PC 371, 404, 409–410 |
| Broadband and band detector levels | DC9, DDF | PC 477, 531 |
| Mixer and internal output | DC7, DEA | PC 452, 554 |

For the default burst, compare `--fixed` with `--fixed --strict-peak`.
The maximum differences in capture counts are 6706 at DC9, 6671 at
DDF and only 2 at DEA. The detector levels therefore give a clearer
test of the tie rule. With Loudness on at volume 20, both store rounding
models predict the same initial weight (182079). A step to volume 40
separates them by just one count after 4096 samples. These predictions
cannot establish an exact match in the four discarded bits.

**Control words.** At MCU addresses `0x08006322`, `0x08006350`,
`0x08005FB8` and `0x08006620`, V15 calls `0x0800471C`. This routine
shifts the single-precision significand to discard fractional bits.
Volume 20 with Loudness off gives P57 = 150059 in this model, one count
below round-to-nearest. The crossover conversion at `0x0800A604` adds
0.5 before flooring. The host power function may differ from MCU
`0x0800B184` by a last bit. Runtime writes for P45 and P58 both use
`00 00 08 00` from `0x0800C78C`, confirming the boot smoothing step.

**Loudness.** The trace supports the following interpretation of the
[low and high Loudness block](https://wiki.analog.com/resources/tools-software/sigmastudio/toolbox/adialgorithms/loudnesslowandhigh).
The evidence for each factor is separate.

| PC | Candidate operation |
|---|---|
| 353–361 | Smooth P52 into DB9 using ROM 114. Assume 1/4096. |
| 362–369 | Keep DB9 in accumulator A and DA4. Subtract DB6 squared, store the error at DA5, then add the error times ROM 10D to DB6 to form DB7. Assume 1/32. |
| 370–373 | Load unity into B. Interpret `2449` and `2027` as a subtraction and conditional zero, producing max(0, 1 − DA4) at DA7. |
| 374–401 | Process both mono copies through the low and high filters. |
| 402–427 | A holds the direct product. B forms DB7 × DA7 via two `E401` stores. Add this weight times DB4 or DB5 to A, then average the two branches. |
| 428–430 | Select the direct or processed signal with P54/P55. |

At volume 20 with Loudness on and controls initialized settled, the model
gives P57 = 838860, P52 = 1500599 and filtered weight = 2913272
(0.347289 in 5.23). A step to volume 40 gives weights 2912603 after one
sample and 2114671 after 4096 samples. These values depend on the assumed
ROM constants, store semantics and initial state.

**Cross-check against A100 V44.** The 68 active Loudness operations at
B100 PC 353–423 match DSP20E 449–519 and DSP21E 431–501 in order.
The A100 processes separate left and right signals where the B100 feeds
both branches the same signal. See the [constant ROM comparison](#sigmadsp-constant-rom)
for the address mapping and a test that separates the two update rates.

**Peak timing.** PC 463–476 and 517–530 use matching operations. The
candidate interpretation tests the old counter, subtracts decay if it
has expired, then compares this candidate level with the new log level.
Two `E227` stores share the comparison and update the envelope and hold
together. The counter test and conditional decrement follow the reload.
With a new peak at sample 0 the counter ends that sample at 2399. The
first decrease is at sample 2400. Inject an equal peak directly into
the detector at sample 1200 and the first decrease moves to 3600.
`--strict-peak` changes only the equality rule and predicts 2400 instead.
This is a detector test. Input filtering changes the peaks of a WAV file.

The same 13 timing operations recur five times in DSP20E and three
times in DSP21E. To compare them, skip interleaved log result stores
(`F600`) as well as idle words. The zero-counter case favors an
inclusive comparison. If decrement stops at zero, `2267` must allow
decay at zero. If its condition is shared by `E227`, equal peaks reload
the hold. The six A100 bass-band blocks also conditionally smooth the
interpolated gain (for example DSP20E PC 751–758). Both B100 blocks
apply it directly at PC 492–494 and 546–548.

The integer logarithm estimates log₂ of squared amplitude divided by four.
It uses the [lower-range table convention](https://ez.analog.com/dsp/sigmadsp/f/q-a/65577/is-there-any-documentation-for-the-adau170x-s-log-lookup-table)
of 32 power doublings, clamped to rows 0–32. This puts unity at row 30.
Using 3.0103 dB per row gives 150.48 dB/s for 273 counts per sample,
versus the nominal 150 dB/s. The [log approximation](#b100-logarithm-instruction),
equality flags and low-word layout still require reference data.

**Clipping and rounding.** The [ADAU1701 datasheet, Figure 29](https://www.analog.com/media/en/technical-documentation/data-sheets/adau1701.pdf#page=29)
specifies independent 24-bit output clipping to −8388608…8388607.
Internally the model uses wide integer sums, retains low feedback bits,
shifts right by 23 and saturates signed 28-bit data stores. `--nearest`
adds half a unit before the store shift. `--wrap` wraps overflowing
stores instead. Neither option changes the output clipper. Accumulator
overflow, selector crossfades and sample timing of MCU writes are unmodeled.

For the default burst, changing only the tie rule changes 10,781 of
48,000 PCM words, with a maximum difference of 22 counts. With
`--master S100 --cross 59 --loudness` at volume 60, 231 samples exceed
the PCM range with zero internal store overflows. These are regression
checks against the model. Distinguishing the candidates requires a
sample-aligned digital reference or internal DSP readback with known
inputs and state. A microphone cannot resolve individual data words.

**Comparing digital references.** Supply a sample-aligned 48 kHz,
24-bit PCM WAV with the same length as the run including any tail.
Mono checks the first port. Stereo checks both in PC 555, 559 order.
The simulator reports exact matches, the first differing zero-based
sample and maximum absolute error in 24-bit counts for each port.
The exit status is 0 for an exact match, 1 for differences and 2 for
invalid inputs. No alignment, scaling or polarity correction is applied.

```sh
python3 tools/b100_sim.py --fixed --wireless input.wav --reference captured.wav
```

For an offline check, create a baseline with `--fixed --wav baseline.wav`
using the default burst. Compare against it with `--fixed --reference
baseline.wav`. Adding `--nearest` produces the first difference at sample
44. Adding only `--strict-peak` produces it at 3771. This checks how
well the test separates the hypotheses. A simulator-generated baseline
cannot establish which one the hardware implements.

#### B100 logarithm instruction

**Observed sequence.** `python3 tools/sigma_rom.py` checks ten sites.
At B100 PC 451–452 the same sample supplies both factors of a product.
`E201/F201` store the pair at DD3/DD2. `2001/3401` read those slots
in reverse order with the same ROM operand 10A (proposed ¼). After
one idle word comes `8201` with operand 108 (proposed unity). The
second detector repeats this sequence 54 words later.

| Program | Log PCs (decimal) | First result store at PC + 3 |
|---|---|---|
| B100 V15 | 459, 513 | `F601` to DCF, DE5 respectively |
| A100 DSP20E | 617, then 721, 770, 845, 894 | `F600` to D8E4, then D90E for each mono band |
| A100 DSP21E | 599, then 709, 758 | `F600` to D8D8, then D906 for each mono band |

The A100 uses `8200`, ROM 50A/508 and no idle word before the log.
It fills the next two slots with a counter copy or stereo offset work.
This establishes the store schedule in these images. The minimum
latency of the hardware remains unknown. The B100 compares the stored
result with the candidate envelope at PC 468/522, before table indexing.

**Precision constraints.** For signed raw 5.23 input `x`, the candidate
scaled power is `z = x² / 2⁴⁸`. The default model returns
`floor(2¹⁸ × clamp(32 + log₂(z), 0, 32))`, with zero mapped to zero.
The first boundary is |x| = 256 (−90.31 dBFS), where z = 2⁻³².
Truncating z to 23 fractional bits would collapse rows 0 through 8
to zero, with the first nonzero power at −63.22 dBFS. The paired
operations are consistent with retaining more precision. A 5.23 result
spanning 32 intervals can carry **at most 18 fractional bits per row**.
The firmware does not tell us how many are significant.

**Model comparison.** Use `--fixed --log-model` with the names below.
Each alternative changes one assumption. `q46` and `q32` truncate z
to that many fractional bits. `frac14` clears the four lowest bits of
the fresh log result only. `linear` substitutes m − 1 for log₂(m) on
the normalized mantissa 1 ≤ m < 2. The default `ideal` uses integer
successive squaring. Fixed CSV traces include `wide_log_q23` and
`band_log_q23` before peak hold.

For static gain, feed each V15 detector directly with ascending
`round(256 × 2^(i/512))` for i = 0…8192. The gain column gives the
largest absolute dB difference across both tables. PCM columns compare
the complete 48,000-sample default burst against the simulated baseline.

| Model | Max gain difference (dB) | Changed PCM words | Max PCM difference (counts) |
|---|---:|---:|---:|
| q46 | 0.00000040 | 0 | 0 |
| q32 | 0.01405 | 9,908 | 18 |
| frac14 | 0.0002055 | 32,583 | 1,696 |
| linear | 0.25632 | 45,380 | 126,789 |

```sh
python3 tools/b100_sim.py --fixed --wav baseline.wav
python3 tools/b100_sim.py --fixed --log-model frac14 --reference baseline.wav
```

The second command reports differences and exits with status 1.
At samples 16655–16656, broadband inputs −247369 and −247367 give
5198999 and 5198993 in the default model. Both become 5198992 with
`frac14`, reloading the inclusive hold counter. This explains how
small static errors can also change the timing.

**Two readings that separate the candidates.** Start either detector
with empty history. Inject raw 257 directly at its input at sample 0,
then zero for 2400 samples. Read the held envelope (DC9 or DDF) in
5.19 at sample 0 and after the first 273-count decay at sample 2400.
The subtraction happens before discarding the low four bits.

| Model | Fresh log (5.23 raw) | Envelope at 0 (5.19 raw) | Envelope at 2400 (5.19 raw) |
|---|---:|---:|---:|
| ideal | 2948 | 184 | 167 |
| q46 | 2943 | 183 | 166 |
| q32 | 0 | 0 | 0 |
| frac14 | 2944 | 184 | 166 |
| linear | 2052 | 128 | 111 |

For `q46`, even inputs are unchanged and odd squares lose one count
because x² modulo 4 is always 0 or 1. The largest possible change
above the floor is bounded by ⌈2¹⁸ log₂(66049/66048)⌉ = 6 counts.
The two readings distinguish all five predictions under the assumed
timing and capture format. Upstream filters prevent a WAV impulse of
257 from reproducing this direct detector test. No chip readback was
used to select a model.

**Full signal path.** For the default one-second burst, the simulated
`wide_level_q19` column also separates the models at samples 316 and
3774. This [regression test](../tests/test_b100_fixed.py) runs the
filters and detector together. The predictions are sensitive to exact
sample alignment, startup state and filter arithmetic.

| Model | DC9 at 316 | DC9 at 3774 |
|---|---:|---:|
| ideal | 4067 | 112903 |
| q46 | 4066 | 112903 |
| q32 | 0 | 112765 |
| frac14 | 4067 | 112902 |
| linear | 3076 | 112309 |

#### SigmaDSP constant ROM

Run the [offline comparison](../tools/sigma_rom.py) with
`python3 tools/sigma_rom.py`. It checks the hashes of both local images
and counts operands in B100 V15 and A100 V44 stereo, 2.1 and factory
test programs. The test program starts at `0x2A608` in the ATMEL address
space (loader literals at `0x2DFB0` and `0x2DFB4`).

**Observed addresses.** Matching the Loudness and detector sequences
gives 124 paired operand uses across five slots. Every A100 operand
is the B100 operand plus `0x400`. The comparison skips idle slots and
the separately scheduled log result store. It ignores bit 0 in ordinary
operations but keeps it in conditional operations so that `E226` and
`E227` remain distinct. The B100 broadband block is the template for
six A100 mono bands. Only the common timing and index section is used
for the two A100 stereo limiters. Counts include repeated template uses.

**Candidate values.** A single rule fits the observed uses. For a slot
`s` (low byte of the operand), the proposed raw 5.23 word is
`1 << (31 − s)`. This assumes a power-of-two sequence halving at each
successive slot. The images contain operand addresses, not ROM contents.
The simulator uses only observed addresses. A dash means no use found
in the examined programs.

| B100 | A100 | Paired uses | Raw word | Candidate value | Evidence |
|---|---|---:|---:|---:|---|
| — | 507 | 0 | 16777216 | 2 | Stereo range comparison, DSP20E PC 609. Value inferred from spacing |
| 108 | 508 | 100 | 8388608 | 1 | Signal copies and unity products |
| 10A | 50A | 12 | 2097152 | 1/4 | Squared detector input and stereo log offset |
| — | 50C | 0 | 524288 | 1/16 | Stereo pre-scaling, PC 590 and 594 |
| 10D | 50D | 2 | 262144 | 1/32 | Root error update. Magnitude inferred from spacing |
| 113 | — | 0 | 4096 | 1/2048 | Nine B100 selector comparisons. No paired operand |
| 114 | 514 | 2 | 2048 | 1/4096 | Loudness slew. Same proposed rate as the known P45/P58 volume ramps |
| — | 518 | 0 | 128 | 1/65536 | Oscillator phase increment |
| 11A | 51A | 8 | 32 | 1/262144 | Gain table index scaling |
| — | 51F | 0 | 1 | 1/8388608 | Counter increment, PC 46–52, and minimum volume step |

**Checks on the spacing**

- Both B100 tables and all six A100 band tables have 32 intervals.
  Multiplication by raw 32 converts normalized unity to integer index 32.
  The A100 stereo limiter uses the same scale with a wider log range.
  Multiplying the signal by 1/16 before squaring removes eight doublings
  of power. The proposed 1/4 offset at DSP20E PC 618–622 restores
  exactly eight intervals. This checks the relationship between the
  three constants under the log model.
- At A100 PC 121–132, P36 is 255 and the code interpolates between
  indexed reads based at 400 and 401. Assuming a 256-position phase
  wrap, a raw scale of 128 advances half a cycle per sample at unity,
  consistent with [ADI's oscillator convention](https://ez.analog.com/dsp/sigmadsp/f/q-a/66645/adau1701-tool-block-vco-frequency-resolution).
  P26 = 307582 gives 879.9992 Hz at 48 kHz. This is the initial control
  value, not a measured frequency.

**Separating the Loudness rates.** Start the integer model at volume 20
with Loudness on and one silent sample. Change volume to 40 and inspect
the [5.19 predictions](#b100-fixed-point-emulation) after another 480
samples (10 ms). All three models below start at weight 182079.

| Candidate | Control DA4 | Root DB7 | Weight DA5 |
|---|---:|---:|---:|
| Proposed ROM | 141398 | 269495 | 196813 |
| Halve 10D only | 141398 | 266401 | 194554 |
| Halve 114 only | 118288 | 247287 | 191495 |

DA4 isolates the slew rate. DB7 then tests the root update at that
control value. The [regression test](../tests/test_sigma_rom.py)
reproduces these predictions without audio playback. Actual internal
samples or a verified ROM listing would be needed to confirm the values.

### S100 control of the B100

Static analysis of the S100 `mcuV3200` image shows a different pair of
presets. The [S100 enable setting](PROTOCOL.md#s100-partner-settings)
selects **code 9 when off and 59 when on**. B100 V15 converts these to
**46 and 103 Hz**. A preset in the off state says nothing about whether
the sub is audible. These values do not apply to the A100.

Offsets here count from the start of `S100_host.bin`. The MIPS16 routine
at `0x61458` reads the enable byte via `0x71620`, puts the code at +31
in two partner records and conditionally sends type 1, subcommand 5 at
`0x61496` and `0x614C4`. The builder at `0x48080` dispatches to `0x48128`
and appends the code after the nine-byte ID. A second path at `0x26A0A`
compares a partner's settings with the preset, phase 0 and radio gain 0,
and issues corrections through the same builder at `0x26B12`.

The S100 separately applies B100 distance in its own audio processing.
The change handler at `0x2C112` calls `0x6C498`, which sends
`(100 − distance) × 167772` to parameter 1355 through the four-byte
writer at `0x6A6CC`. The B100 V15 partner parser has no distance field.
The delay in samples and the behaviour on physical S100 hardware remain
unverified.

The S100 also builds a sync frame at file offset `0x69618`, called from
`0x26B32`. It sends `10 07 0F 10 02 00` followed by crossover, phase
and gain from record offsets 31–33. The B100 parser at `0x080069CE`
recognizes the inner `0F 10`, reads master type 2 and passes it to
`0x080065C0` on a change. This connects the S100 sender directly to
the master selector without relying on the shell command names.

## LS9 module inventory

Read-only over the [root shell](#root-shell-on-the-ls9) on the chief A100,
build 3957.

| Part | Finding | Source |
|---|---|---|
| Module | **LS9AC11DBT**, model number `LS1.5` | NV `HardwarePlatform`, `Model_num`, `ro.board.platform` |
| SoC | Dual ARMv7 Cortex-A7 (part `0xc07`) with NEON and VFPv4, about 200 MB RAM | `/proc/cpuinfo`, `/proc/meminfo` |
| SoC family | **Marvell 88DE3006** (Berlin family, audio driver `snd_berlin`) | LS9 datasheet block diagram, saved `/lsync/dmesg.txt` |
| UART0 | 16550A at MMIO `0xF7FC9000`, IRQ 200, 115200 baud. Its byte counters grow with every port 50007 poll. **This is the controller link.** | `/proc/tty/driver/serial`, `busybox stty` |
| UART1 | Registered at MMIO `0xF7FCA000` with no hardware detected. `luci_service` opens it and reads the controller's data through the custom `ioctl 0x1234` on it. Writes go to `ttyS0`. | `/proc/tty/driver/serial`, open descriptors |
| Console | The kernel console is also on `ttyS0`, at console log level 0, so routine kernel messages stay off the link | `/proc/cmdline`, `/proc/consoles`, `/proc/sys/kernel/printk` |
| I²C `0x1A` | Wolfson **WM8904** codec, driver bound. It has a DAC, an ADC, line and headphone outputs and a 5-band EQ (currently off). The module datasheet shows no codec, so this chip is probably on the A100 mainboard. | `/sys/bus/i2c/devices`, datasheet |
| I²C `0x19` | `pg86x`, the module's Marvell **88PG868** PMIC | `/sys/bus/i2c/devices`, datasheet |
| I²C `0x64` | Registered as `crypto`, no driver bound. The datasheet places a "Libre Crypto IC" on I2C0. An Apple MFi chip would not show here: the kernel registers none, but NV `ACPpresent` is 1, so userspace may use one through `/dev/i2c-0`. | `/sys/bus/i2c/devices`, datasheet |
| Wi-Fi and Bluetooth | Marvell **88W8887** over SDIO (`sd8xxx` / `bt8xxx` drivers) | `/proc/modules`, datasheet |
| Audio output | ALSA card `marvell-wm8904`. During AirPlay, `airplay_v2` writes 48 kHz, `S32_LE`, two channels, interleaved, with 1024-frame periods. The Berlin audio-out block (`berlin_module_aout`) and an I²S controller at `0xF7E81500` serve it. | `/proc/asound`, `/proc/interrupts`, `/sys/devices/soc.0` |
| Audio clocks | NV `MCLK` = 12 000 000 Hz, i.e. 250 × fs at 48 kHz. NV `spdif` is empty, so the module uses its default I²S output. `RoonOutputType` = `digital`. | LUCI `0xD0` |
| USB host | Exar **XR22800** hub (`04e2:0800`), drawn outside the module in the datasheet and so probably on the A100 mainboard, with USB Ethernet (`cdc_ether`, `eth0`, down, no cable), a USB I²C master and a USB GPIO expander. The last two enumerate as HID devices with no firmware user. | `/sys/bus/usb/devices`, string search |
| Other | DesignWare SPI at `0xF7E81C00` (no interrupts), four 32-line GPIO controllers, watchdog, temperature sensor, NAND controller, two SDHCI hosts. Nodes `amp.7`, `gpio.3` and `gpio.4` exist with no driver bound. In the Marvell kernel source, "AMP" is Marvell's media-platform shared memory (`shm_amp`) and `pe` its presentation engine. Neither is an audio amplifier. | `/sys/devices/soc.0` |
| Kernel image | The boot partition holds a gzip initrd and a second high-entropy image with no compression signature, probably an encrypted kernel. No device tree blob is readable, and this kernel has no `/proc/device-tree` or `debugfs`. | REA byte entropy of `mtd7`, header check |

### LS9 user guide

The module's user guide (Rev 3.3.1, 2016, FCC exhibit 2974256) documents the
platform features the A100 builds on.

**Four update paths.**

| Method | How | A100 relevance |
|---|---|---|
| PC / laptop | Libre's evaluation kit samples a USB boot control during power-up. Its upgrade procedure continues with a host package and a NAND write. | The [A100 boot control and USB route](#a100-usb-boot-evidence) are unverified. The EVK upgrade procedure changes persistent storage. |
| USB stick | `83_IMAGE` in the root of a USB stick, then `usb_update` or the web page | Needs a working LS9 and a USB storage port behind the hub |
| Network | Web page "Network" method, image fetched from an SMB share | The `network_update_xmodem.sh` / `mount -t cifs` path in the firmware |
| **Host only** | Web page "Network (HOST ONLY)", host binary fetched from an SMB share and sent to the controller by XMODEM | **Controller firmware update through the LS9**, see below |

**Controller updates.** The guide says the host MCU "must be in an X-Modem
receive mode", with packets of 128 or 1024 bytes (NV `xmodem_pkt_size`). The
A100 sets 128, not the documented default of 1024. The firmware script stops
`process_manager` and runs `XmodemTransfer` on `/dev/ttyS0`, the same UART as
the LUCI link. So the controller has an XMODEM-receiving bootloader reachable
from the LS9. A future open controller firmware could be installed without
opening the speaker. A bad image could leave the controller without a working
application, though, so test the controller's recovery first.

**TCP/IP tunnelling.** The guide describes tunnelling as the way a host MCU
"can build their own proprietary protocol using LUCI tunneling". That is the
Revox port 50007 protocol. The full LUCI specification is a separate Libre
tech note, "LS_Light_Weight_Universal_Control_Interface", which we do not have.

**Configured values on the A100**, read with `getenv` over SSH:

| NV item | Default in the guide | A100 |
|---|---|---|
| `LRCK` | 44 100 | **48000** |
| `MCLK` | 12 000 000 | 12000000 |
| `spdif` | 0 (I²S) | 0 |
| `HOST_BAUDRATE` | 57600 | **115200** |
| `hostpresent` | 1 to enable the host UART | 1 |
| `xmodem_pkt_size` | 1024 | **128** |
| `ACPpresent` | 1 | 1 |
| `BT_CONTROLLER` | 1 | 3 |

The internal photos of the 2017 filing show two Marvell chips, Toshiba
TC58NVG1S3HTA00 NAND and a component marked `SW1` inside the shielded
area. The [revision comparison](#a100-usb-boot-evidence) explains why its
function on the A100 remains an open question.

### LS9-AC11DBT connector J1

From the module datasheet ("Network Media Module", Ver. 2.3, FCC exhibit
3586795). The module runs on 3.3 V ±5 %, is I²S master only, and cannot use
I²S and S/PDIF at the same time. The A100's 12 MHz MCLK and default I²S output
match it. A replacement DSP stage has to accept a 12 MHz master clock with
48 kHz frames, unless the replacement also changes the LS9 setting.

| J1 pin | Signal | Use on the A100 |
|---:|---|---|
| 1, 2, 3 | 3V3 | Module supply |
| 7 / 9 | I2C0 SCL / SDA | WM8904, PMIC and crypto chip as seen from Linux |
| 8 | MCLK | I²S master clock out, 12 MHz per NV `MCLK` |
| 10 / 12 | BCLK / LRCLK | I²S bit and frame clock out, 48 kHz frames |
| 11 | `RESET#` | Active-low power-on reset. Probably driven by the controller's "POWER" sequence. |
| 14 | `I2S_TXD1` / S/PDIF | Audio data out |
| 20, 34 | `I2S_RXD1` | Audio data in, a possible Aux-In path |
| 17 / 21 / 23 / 67 | USB VBUS / DP / DM / USB_ID | The module's only USB port (OTG) |
| 43 / 45 | UART1 TXD / RXD | Host link on module revision 1.1, debug otherwise |
| 49 / 51 | UART0 TXD / RXD | **Host link on module revision 1.2** |
| 53, 55, 59, 65 | SPI or GPIO 8, 9, 10, 5 | Unused by the A100 firmware so far |

Linux uses UART0 for the controller and reports UART1 as `unknown`.
This is consistent with the revision 1.2 pin assignment. Neither the
module revision nor the physical routing follows from the Linux device
number alone. Figure 8-1 in the datasheet shows a UART selection switch
on the evaluation board. The A100 rear FTDI reaches the V44 console.

**Volume is not applied on the LS9.** The LS9's ALSA `Master Volume` and
the WM8904 `Digital Playback Volume` both read 42, but they stayed at 42 when
the speaker volume went from 42 to 40. The controller applies the speaker
volume in DSP20E. Whether `Master` sits in the playback path remains open.
The WM8904 line and headphone outputs are on at level 57. If the DSP used the
WM8904's analog output, its DAC would sit at a fixed -40.5 dB (42 on a scale
of -72 dB in 0.75 dB steps). That favours a digital I²S feed to the DSP, but
the board has to confirm it.

No controller image is stored on the LS9. Its writable areas
(`/factory_setting`, `/system/chrome`, `/lsync`) contain none. A downloaded
update would land in the RAM-backed `/fw`, which does not survive a restart.

The Wi-Fi driver logged 26–56 % frame-check errors during this session,
which fits the "bad" RSSI rating in the device status.

## LS9 to controller link

The table and frame layout come from the decompiled `/system/bin/luci_service`
in build 3957 (SHA-256 `3894bc68…5ec04e`). Addresses are Ghidra addresses
with image base `0x10000`. The traffic further down comes from the LS9's own
log of the link. Nothing here was measured on the board's wires.

| Item | Finding | Where |
|---|---|---|
| Devices | Opens `/dev/ttyS1` (descriptor 10) and `/dev/ttyS0` (descriptor 11) and fails if either is missing | `0x2211c`, `/proc/1040/fd` |
| Enable | NV `hostpresent` (uid `0x10`) must be `1`. The A100 reads `1`. | `0x222ec` |
| Baud rate | NV `HOST_BAUDRATE` (uid `0x61`) selects 9600, 19200, 38400, 57600 or 115200. Another value leaves the port setting unchanged. **The A100 reads 115200.** | `0x2211c` and table |
| Writes | `write()` on `ttyS0` | `0x21f60` |
| Reads | `ioctl(fd, 0x1234, buf)` on `ttyS1`, polled every millisecond, into a ring buffer | `0x21978` |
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

**Acknowledgements depend on the command.** The log shows empty 10-byte
replies with the same ID. It omits the outgoing status byte. In build 3957
the normal successful SET path at `0x1A708` checks byte 13 of the message
record. If clear, `0x1A716`–`0x1A72A` passes type 2, status 1, the original
ID and remote, and an empty payload to `0x19D60`. This includes `IsAllowed`
and `Play Control`. The UART writer and serializer above give the predicted
`IsAllowed` ACK `AA AA 02 00 0B 01 83 BB 00 00`. This is a reconstruction,
not a wire capture. The flag is set for volume and tunnel data, which skip
this generic ACK. GET can return data directly with type 1, status 1
(`0x1A638`). Special handlers and errors have separate paths.

V44 checks the length at `0x33F02` and dispatches on ID and type at
`0x23A40` without a global status check. An empty type 2 `0x0B` cancels
timer 6 and runs the handover at `0x23BB2`. Volume and tunnel data check
for nonzero length at `0x23BF6` and `0x23CE6`. The version handler at
`0x23B16` takes type 1. Only one port 50007 request was in flight at a
time. The next one followed about 100 ms after the controller's reply.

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
later `5`. The firmware confirms that it moves the radio away from the
Wi-Fi channel (see [below](#what-the-controller-does-with-ls9-messages)).
The controller holds the Wi-Fi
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

### What the controller does with LS9 messages

A single function at `0x23A40` in the V44 controller image handles every
LUCI frame from the LS9. The table lists every message ID it reacts to.
Names come from the `luci_service` message table. Any other ID is ignored.
This is the receive side that open firmware on the LS9 must reproduce to
keep the stock controller working. Statically derived, not traced on the
wire.

| ID | LUCI name | Type | What the controller does |
|---|---|---|---|
| `0xAAAA` | `UART_READY` | push | Resets its link state and queues five startup jobs (`0x20`, `0x57`, `0x62`, `0x3F`, `0x54`). This starts the boot handshake shown above |
| `0x05` | `Version info` | reply | Stores 6 bytes as the LS9 version (`3957`) |
| `0x5A` | `Device Name` | any | Stores up to 31 bytes as the speaker name |
| `0x5B` | `Device Mac ID` | push | `Eth0:` or `Wlan0:` followed by a MAC stores that MAC. Any other payload is the IP address and logs `connect wlan OK` |
| `0x7C` | `netstatus` | push | Parses `n#1,n#2,…`, updates the network state and LEDs |
| `0x97` | `RSSI` | reply | Stores the dBm value, rates it 1–4 and pushes group 2 `0x54` `{"RSSI":n}` when the rating changes |
| `0xFD` | `DeviceBandwidth` | push | Stores the Wi-Fi channel and picks the Kleernet band (below) |
| `0xD0` | `NV Read` | push | `netif:` + `eth0`/`wlan0`/`auto`, and the `ssid:` and `passphrase:` values, which it keeps |
| `0x67` | `ddms status` | push | `MASTER`/`SLAVE`/`FREE` and `STEREO`/`LEFT`/`RIGHT` set the multi-room role and channel |
| `0x6F` | `Tunnel Start` | push | Cancels tunnel retries (timer 8) |
| `0x70` | `Tunnel Data` | push | Passes the payload to the port 50007 handler at `0x2262C` |
| `0x2A` | `RemoteUI` | push | Parses the BrowseView/PlayView JSON |
| `0x31` | `Current Time` | push | Marks the LS9 as playing and rearms the two-second playback timer (timer 11) |
| `0x32` | `Current Source` | push | Stores the LS9 source number at `0x20000032` (handler `0x23E8E`). This can differ from the controller's playback source |
| `0x33` | `Play Status` | push | Stores the first character. On `0`, which means playing, it makes the network the current source unless Analog IN (source 25) is selected |
| `0x36` | `is play status value` | push | `success` or failure of the last play request |
| `0x40` | `volume control` | push | Sets the speaker volume (clamped to 100) and saves it, unless muted or locked. **AirPlay and Cast volume reaches the amplifier this way** |
| `0x0A` | `IsAllowedRequest` | push | Stores the requested source and answers `IsAllowed` `1` at once. Timer 6 allows up to five retries |
| `0x0B` | `IsAllowed` | push | The LS9's reply to the controller's `IsAllowed`. Cancels the retry and runs the source handover (below) |
| `0x46` | `host App control` | push | `GENERIC_FAV_PLAY_SUCCESS` confirms a favourite started |
| `0x61` | `external input start stop` | push | Cancels external input retries (timer 10) |
| `0x72` | `RebootRequest` | push | Reinitializes the LS9 interface twice, closes the radio driver, mutes the amplifier and clears timers before returning to state 2. See [recovery](A100_BOOT.md#recovery-paths) |
| `0x8C`–`0x8F` | `WPS_STATUS`, `WPS Triggger`, `Wac start`, `Wac status` | push | Store the WPS and Wireless Accessory Configuration (WAC) setup states |
| `0xD1` | `BT` | push | `GETREMOTENAME,` stores the phone's Bluetooth name (28 characters at most). `LOCALBTADDR,` stores the speaker's Bluetooth address. Two other payload lengths set connection states |
| `0x42`, `0xABCD` | `Firmeware_progress`, unnamed | push | A 5-byte payload logs `Message-Box 66 (Firmware Upgrade Progress)` |
| `0x45` | `RequestForFirmwareUpgrade` | push | Queues the update job `0x28` |
| `0xDF` | `FirmUpg_reb_internet` | push | Sets the update state in the device status (below) |

**The controller matches several payloads by length, not by text.** In
`FirmUpg_reb_internet`, a 20-byte payload must be `NEW_UPDATE_AVAILABLE`.
Other lengths map straight to `UpdateState` codes: 9 bytes → 1 (`NO_UPDATE`),
14 → 2, 15 → 3 (6 if it starts with `C`, as in `CRC_CHECK_ERROR`), 13 → 4,
22 → 5. The strings in brackets are LS9 strings of matching length, so that
mapping is inferred. An LS9 replacement must send byte-exact strings.

**Wi-Fi rating.** `RSSI` in the device status is computed from the dBm value:
−44 dBm or better is 1, −45 to −64 is 2, −65 to −79 is 3, and −80 or worse is
4. A reading of −67 dBm therefore shows as 3 (bad).

**Kleernet band follows the Wi-Fi channel.** `DeviceBandwidth` stores the
channel and classifies it: 1–13 as 2.4 GHz, 14–111 as lower 5 GHz, and 112
or above as upper 5 GHz. When the radio frequency setting is 10, the
default, the controller writes Kleernet register `0xCD` (`Band Channel %d`).
Upper 5 GHz Wi-Fi gives 5, otherwise 6. The shell's help text
`D83 fre (…4:24;5:52;6:58;…)` names 5 as the 5.2 GHz band and 6 as the
5.8 GHz band. With Wi-Fi on channel 116 the radio therefore moves to 5.2 GHz.
This matches the boot log, which shows `Band Channel 6` before the LS9
reports the channel and `5` after.

### What the controller sends to the LS9

The controller builds every LUCI frame in one function at `0x37A70`:
`AA AA [type] [id u16] 00 00 00 [length u16] [payload]`. **The status byte
and the CRC field are always zero.** The LS9 accepts that because NV
`CRCenable` is `false` and a zero CRC field skips the check. Port 50007
replies and pushes go through `0x3A494`, which wraps the binary frame in
`Tunnel Data` (`0x70`).

The dispatcher at `0x28460` indexes 104 slots at `0x28E3C` for fixed
LUCI requests. These job numbers and the [timer IDs](#controller-timers-on-a100-v44)
belong to separate tables. Type 1 is a get, type 2 a set or command.

| Area | Messages (job number in brackets) |
|---|---|
| Startup | `Host version info` `0x06` with `44` (`0x20`) or `0` (`0x45`), `Device Name` get `0x5A` (`0x57`), `NV Read` `READ_netif` (`0x62`), `Version info` get `0x05` (`0x3F`), `Device Mac ID` `0x5B` empty (`0x54`) or `IPADDR` (`0x53`), `CastVersionInfo` `0x07` (`0x55`), `DeviceBandwidth` `0xFD` (`0x56`), `Tunnel Start` `0x6F` `50007` (`0x1C`) |
| Polling | `netstatus` `0x7C` (`0x03`), `RSSI` get `0x97` (`0x02`), `Current Source` get `0x32` (`0x01`), `net conf` get `0x7D` (`0x04`) |
| Playback | `Play Control` `0x28`: `PLAY`, `PAUSE`, `RESUME`, `STOP`, `NEXT`, `PREV`, `MUTE`, `UNMUTE`. `Current Source` `0x32` `9` (`0x24`). `host App control` `0x46` `PLAYUSB` (`0x40`) |
| Source arbitration | `IsAllowed` `0x0B` `1` or `0` (`0x07`, `0x08`). `Airplay Control` `0x0C`: `PREVENT`, `BUSY`, `ALLOW`, `AVAILABLE` (`0x4F`–`0x52`). `in start` `0x5F` / `in stop` `0x60`, `external input start stop` `0x61` `START`/`STOP`, `DMR Start` `0xE4` / `DMR Stop` `0xE3` |
| Multi-room | `ddms` `0x64`: `SETMASTER`, `SETSLAVE`, `SETFREE`. `ddms ooh master` `0x65`, `ddms ooh slave` `0x66` |
| Bluetooth | `BT` `0xD1`: `ENTPAIR`, `EXTPAIR`, `ENTCONNECTABLE`, `EXTCONNECTABLE`, `AUTOCON`, `ON`, `OFF`, `DISCONNECT`, `GETLOCALBTADDR`. `PairMode` `0xD7` `0`/`1`, `ShareMode` `0xD6` |
| Network setup | `Wac start` `0x8E`, `Wac stop` `0x90`, `WPS Triggger` `0x8D`, `network link up or down status` `0x86` `LINKUP`/`LINKDOWN` |
| NV | Reads `READ_ssid`, `READ_passphrase`, `READ_p2p_state`, `READ_DDMSOOHmode`, `READ_CUSTVersion`, `READ_Country`, `READ_BT_DeviceName`. Writes `WRITE_netif,wlan0`/`eth0`, `WRITE_telnet,0`/`1`, and `WRITE_fwdownload_xml,` with the normal or the `test/` update URL (`0x66`, `0x67`) |
| Power and battery | `Gracefull Shutdown` `0x25` (`0x0B`), `OnReboot` `0x73` (`0x0E`), `BatteryPower` `0xE8` `TRUE`/`FALSE` (`0x43`, `0x44`) |
| Update | `FirmUpg_reb_internet` `0xDF` `YES`/`NO`, `FwUpgrade` `0x41` `usbf,0,0,0`, `FirmwareUpgradeStart` `0xD3` `start`, `FORCED_UPDATE` `0xEE` `0,0,0,0` |
| **Destructive** | `FACTORY_DEFAULT` `0x96` (`0x23`) |
| Unused on the A100 | `Mic Control` `0xE9` (`ENABLE_MICS`, `DISABLE_MICS`, `START_MIC`, `STOP_MIC`). The A100 has no microphones, so this is shared code |

A few messages carry computed payloads and are sent outside the table:
`volume control` `0x40` with the new volume, `speaker type` `0x6A`
`SETSTEREO`, `host App control` `0x46` with `FAV_SAVE:n` and `FAV_PLAY:n`,
`net conf` `0x7D` from `cmd setwlan`, `Device Name` `0x5A` and
`WRITE_BT_DeviceName,…` when the name changes, and `Remote key` `0x29`
next to the `PLAYITEM:DIRECT:` string, probably for `cmd url`.

**This matches the observed boot.** `UART_READY` queues jobs `0x20`,
`0x57`, `0x62`, `0x3F` and `0x54`. Those are `Host version info`,
`Device Name`, `READ_netif`, `Version info` and `Device Mac ID`, which are
the first five controller frames in the [boot handshake](#traffic-observed-on-the-link)
in the same order.

### Controller timers on A100 V44

Both V44 controller variants have **19 byte-identical timer records**.
Run `python3 tools/a100_timers.py` with the two extracted host images in
`fw/host-images/`. The [offline decoder](../tools/a100_timers.py) checks
both hashes and compares the entire 152-byte table before listing the
callback addresses. Matching timer settings alone do not prove that
every callback behaves identically.

| Stage | Atmel | STM32 |
|---|---|---|
| Startup | `0x37950` copies the data following the descriptor at `0x27F9C` to `0x200036E4` | `0x08005CF0` reads the descriptor at `0x0803895C`. Routine `0x080062E4` expands 528 bytes into RAM starting at `0x200000B8`. Timers start at `0x20000128` |
| Arm / cancel | `0x3A598` / `0x3CED8` | `0x08006894` / `0x080068D8` |
| Scan active slots | `0x34134` | `0x080068F0` |
| Dispatch | `0x2F304` uses absolute addresses at `0x3594C` | `0x0800662C` uses halfword offsets after the count at `0x08006640` |

Each record has an ID, a repeat byte, two padding bytes and a 32-bit
little-endian delay in milliseconds. The scanner fires when elapsed time
**exceeds** the delay. Zero means once, 255 means periodic and other
values count down after each firing. Rearming restarts the delay and
reloads the count. The following IDs are decimal. Addresses below refer
to the Atmel image.

| Timer | Delay | Firings per arm | Action |
|---|---:|---:|---|
| 6 | 1 s | 5 | Repeat `IsAllowed 1`. Receipt of `0x0B` cancels it at `0x23BB4` |
| 7 | 20 s | 4 | Request netstatus and arm timer 17. Incoming netstatus rearms timer 7 |
| 8 | 1 s | 5 | Request the port 50007 tunnel and IP address, plus Wi-Fi details on the wireless path. Receipt of `0x6F` cancels it at `0x23E5E` |
| 9 | 3 s | 1 | Enter standby if still in state 3 |
| 10 | 1 s | 5 | Repeat external input `START`. Receipt of `0x61` cancels it at `0x23F36` |
| 11 | 2 s | 1 | Write ASCII `2` to the play status byte at `0x20000030` if position updates stop |
| 17 | 1 s | 1 | Request RSSI if the wireless path is active |

**Implications for an LS9 replacement.** A `Current Time` push writes
ASCII `0` at `0x23B98` and arms timer 11. Its callback at `0x2F47A`
sets the position activity byte to ASCII `2`. At `0x321D4` V44 treats
either `Play Status` (`0x2000002F`) or position activity (`0x20000030`)
equal to ASCII `0` as active and writes the combined result to
`0x2000002E`. In [offline replay](CONTROLLER_REQUIREMENTS.md#playback-and-standby-replay)
an early second tap sent another `PAUSE` even after status `2` arrived.
After timer 11 expired, the same tap sent `RESUME`.
LUCI job 11, which sends shutdown, is unrelated.
Answer source requests and confirm the tunnel promptly because retry
counts are finite.

The `BatteryPower` templates at `0x2871E` and `0x2872C` send
`0xE8` with `TRUE` or `FALSE`. None of the 57 direct Thumb calls to
`0x28460` selects job `0x43` or `0x44`. This leaves indirect paths
unresolved. A replacement should be able to start without receiving
either message.

### Source handover

The LS9 has one ALSA output (`hw:0,0`, 48 kHz, S32_LE, 2 channels, one
substream). `airplay_v2` opens the ALSA `default` device itself with
`snd_pcm_open`. `spotifySingleSpk` uses `AudioTrack` and `LibreDmr` uses
`MediaPlayer`, both served by `mediaserver`. The PCM is open only while
one plays (later live checks found it closed while idle, see
[LS9_SOURCES](LS9_SOURCES.md)). The
controller decides the handover:

1. The LS9 sends `IsAllowedRequest` (`0x0A`) with the new source number.
2. The controller stores it as the new source and answers `IsAllowed`
   (`0x0B`) `1`. The firmware never sends `0` with a fixed value, so the
   controller does not refuse. It can resend the answer five times.
3. On the LS9's `IsAllowed` reply (`0x38EBC`), the controller closes the old
   renderer and opens the new one:
   - old source 1 (AirPlay): `Airplay Control` (`0x0C`) `PREVENT`, `BUSY`,
     `ALLOW`, logged as `CLOSE_AIRPLAY`
   - old source 19 (Bluetooth): a Bluetooth stop routine
   - new source 2 or 12: `DMR Start` (`0xE4`)
   - new source 1 (AirPlay): `Airplay Control` `ALLOW`, `AVAILABLE`, logged
     as `OPEN_AIRPLAY`

Timers 8 and 10 also limit retries of `Tunnel Start` and external-input
`START` to five firings each time they are armed.

**Live check, 2026-12-20.** The LS9's link log recorded two handovers on the
chief A100. The controller's USB log matched each step.

| Time | Direction | Message |
|---|---|---|
| 0 ms | LS9 → ctrl | `IsAllowedRequest` `4` (Spotify Connect, while AirPlay plays) |
| +30 ms | ctrl → LS9 | `IsAllowed` `1`. The LS9 replies with an empty `IsAllowed` |
| +60 ms | LS9 → ctrl | `Current Source` `4`, `AUDIO_OUTPUT_FS` `44100`, `Play Status` `0`, `volume control`, `host App control` `SPEAKER_ACTIVE,4`. USB: `Switch to source:4` |
| +440 ms | ctrl → LS9 | `Airplay Control` `PREVENT`, `BUSY`, `ALLOW`, then `volume control`. USB: `CLOSE_AIRPLAY` |
| 31 s later | LS9 → ctrl | `IsAllowedRequest` `1` (back to AirPlay) |
| +10 ms | ctrl → LS9 | `IsAllowed` `1`. The LS9 sends `SPEAKER_INACTIVE,4`, `Current Source` `1`, `AUDIO_OUTPUT_FS` `48000` |
| +420 ms | ctrl → LS9 | `Airplay Control` `ALLOW`, `AVAILABLE`. USB: `OPEN_AIRPLAY` |

The new renderer reports itself active before the controller closes AirPlay.
Spotify volume changes then reached the amplifier as LS9 `volume control`
pushes (`13`, `17`).

**For a new renderer on the LS9**, such as a Sendspin player, this is the
contract to follow. Request the source with `IsAllowedRequest`, start after
`IsAllowed`, and release the output when the controller hands it to someone
else.

**How the renderers reach `luci_service`.** They use Android Binder through
`libluci_helper.so` (`ILuciTransport`, `writeLocalMessage`,
`writeRemoteMessage`). They do not use the network. Messages from clients
run through `IncomingHouseKeeping` (`0x18A60` in build 3957), which handles
`0x5A`, `0x64`–`0x6C`, `0x71`, `0x8D`, `0x8E` and `0xD0` itself. For any
other ID the intake thread (`0x1A2F0`) checks a flag in the message table
(the 4th word, `0x100`). An unflagged message that does not come from the
internal sender `0x10` is answered with status 2 (error). The flagged IDs
are the LS9's notifications to the controller, among them `IsAllowedRequest`,
`Current Source`, `Play Status`, `volume control`, `Tunnel Start` and
`Tunnel Data`. The controller's own commands are unflagged: `IsAllowed`,
`Airplay Control`, `Play Control`, `host App control`, `FACTORY_DEFAULT`.
The flag lets a client send `IsAllowedRequest` without an error, but not
answer for the controller.

**A network client cannot start a handover.** On 2026-12-20 a port 7777
client sent one `IsAllowedRequest` (`0x0A`, payload `1`) while the chief A100
was on AirPlay. `luci_service` answered with an empty frame, op `0x0000` and
status 3. Nothing reached the controller: the LS9's link log for the whole
window has no `IsAllowedRequest`, and the controller logged no source switch.
A new renderer therefore has to use the LS9's own focus service (below).

**The focus service is `libre.sourceswitch` in `mediaserver`.** The
renderers do not send `IsAllowedRequest` themselves. Libre's
`mediaserver` hosts a Binder service, `libre.sourceswitch` ("SourceSwitch-Native"),
that every renderer uses: `airplay_v2`, both Spotify builds, `LibreDmr`,
`castlucicomm` and `MessageBoxHandler`. The client side is in the LS9's
`libmedia.so` (`SourceSwitchClient`). Decoded from build 3957:

| Interface | Code | Call |
|---|---|---|
| `ISourceSwitch` | 1 | `PlayMySource(listener, sourcetype)`. Returns 1 when the output is granted. `sourcetype` is the Libre source number, e.g. `spotifySingleSpk` passes 4 |
| | 2 | `DisconnectMySource(listener)` |
| | 3 | `NotifyPlaybackStopped()` |
| | 4 | `UpdatePlayerState(listener, state)`, state 0/1/2 as in `Play Status` |
| | 5 | `UpdatePlayerState(sourcetype, state)` |
| | 6 | `DDMSVolumeChangeFromClient(int, int)` |
| `ISourceSwitchListener` (implemented by the renderer) | 1 | `OnSourceSwitchEvent()`, no argument: stop, you lost the output |
| | 2 | `OnPlayControlEvent(text)`: play, pause, next, previous from the keys or app |
| | 3 | `OnVolumeChangeEvent(text)` |
| | 5 | Two strings, not yet named |

Unlike stock Android interfaces, neither interface uses an interface token.
`onTransact` reads the arguments straight from the Parcel.

`PlayMySource` leads to the `isAllowed` path in `mediaserver`, which sends
`IsAllowedRequest` to the controller and stops the current source before it
returns. Spotify plays through Android's `AudioTrack` (AudioFlinger in
`mediaserver`, with `libtinyalsa` below it). `airplay_v2` uses ALSA directly. `/dev/binder` is world-writable
on the LS9.

**What this means for a Sendspin player.** A small program on the LS9 would:

1. register as a source with `PlayMySource` and start after it returns 1
2. stop when listener callback 1 arrives
3. pass `OnPlayControlEvent` (touch keys, app) and `OnVolumeChangeEvent` on
   to the Sendspin server
4. play through `AudioTrack` or `tinyalsa`

Linking the LS9's own `libbinder`, `libutils` and `libmedia` (glibc 2.27,
LLVM `libc++`) is not needed: [ssclient](../tools/ssclient/README.md) is a
raw Binder client without them, and [ls9-player](../ls9-player/README.md)
builds the same messages in Rust. The `sourcetype` should be a source
number the controller handles sensibly. Sources 2 and 12 make it send
`DMR Start`, and sources above 30 change how the previous/next keys are
routed.

### Controller firmware update

Decompiled from `library_fw_update.so` (build 3957). This is the path the
user guide calls "Network (HOST ONLY)", and the same code serves a host
region inside a combined update image. It has not been exercised on an A100.

1. **Image source.** The host image is a byte range in the update file:
   `checkHostUpgrade` seeks to a start offset, reads a size and logs both as
   `check_HostStart` / `val_HostSize`. In the official images these come from
   the `SPLT` trailer described under
   [Controller firmware image](#controller-firmware-image). The "HOST ONLY"
   path takes a separate file from an SMB share instead.
2. **Notify the controller.** `NotifyHostUpgradeStarting` sends LUCI
   **`0x44` `HostImage_Ready`** with a printf-formatted payload that includes
   the image size. This is presumably the controller's cue to enter its
   XMODEM bootloader.
3. **Take over the UART.** `init_uart` sets an Android property (presumably to
   keep `luci_service` off the port), reopens `/dev/ttyS0` raw 8N1 at
   `HOST_BAUDRATE` (115200 on the A100) and flushes it.
4. **Optional watchdog.** If NV `CustomerId` (uid `0xB8`) does not equal a
   built-in 17-byte string, a 960-second timer is armed. The string was not
   recovered.
5. **XMODEM.** `xmodemTransmit` is the common open-source XMODEM sender. It
   waits up to 16 bytes for `C` (CRC-16 mode) or `NAK` (checksum mode), aborts
   on `CAN CAN` and otherwise sends three `CAN`. Blocks are 128 bytes with
   `SOH` when `xmodem_pkt_size` is 128, as on the A100, otherwise 1024 bytes
   with `STX`. The last block is padded with `0x1A`, then `EOT`.
6. **Report.** Progress goes back over LUCI `0x42` (`Firmeware_progress`):
   `100` when done, `255` on failure.

The controller's log once printed `_LBCMD_FW_UP_NET switch`, which looks like
its handler for a network update command. Two things stay unknown. Does the
bootloader survive a failed transfer and come back in receive mode? And does
the controller check the image (CRC, signature, model) before running it?
Answer both before using this path for open controller firmware. Sending
`HostImage_Ready` to a working controller would stop normal operation until
the update completes or times out.

### Controller firmware image

**The controller firmware ships inside the official update files.** The
Studioart app (iOS 1.6.0) reads per-model manifests that the LS9 itself no
longer uses:

| Manifest | `fw_version` / `mcu_version` | Image | CRC32 |
|---|---|---|---|
| `Updates/A100_ATMEL_NEW/fw_update.xml` | p3957 / 44 | `83_IMAGE_NETWORK`, 34 358 106 bytes | `7CD15D3F` |
| `Updates/A100_ST32_NEW/fw_update.xml` | p3957 / 44 | `83_IMAGE_NETWORK`, 34 326 622 bytes | `1196FAAC` |
| `Updates/S100/fw_update.xml` | p3957 / 63 | `83_IMAGE_NETWORK`, 36 936 656 bytes | `F3985801` |

All under `http://update.revox.de/Studioproducts/`. These are the three images
already in the private `fw/` folder. The old
`Studioproducts/A100ATMEL/fw_update.xml` the LS9 reads is empty. The two A100
manifests show that **the A100 was built with two controller variants**, an
Atmel and an STM32 part. This speaker's `fwdownload_xml` points at the Atmel
path.

Behind the two container regions, each file carries a tail:

- a ZIP of `app_rwdata` defaults (Wi-Fi configs, factory certificates, the
  Bluetooth database, `process.json`),
- the controller image,
- `FENV.bin`,
- a ZIP of the web pages,
- a **`SPLT` trailer** that indexes them as pairs of offset and size: host
  image, `FENV`, BSL (empty in all three images), web ZIP.

| Model | Controller image | Load address | Initial SP | Reset |
|---|---|---|---|---|
| A100 Atmel | 243 028 bytes, CRC32 `8D5C3F4D` | **`0x2800`** | `0x20007FF0` | `0x3B0ED` |
| A100 STM32 | 211 544 bytes, CRC32 `F9C5D662` | `0x08005000` | `0x20006180` | `0x080050CD` |
| S100 | 2 821 584 bytes, header `mcuV3200` | MCU payload at `0x9D00B000` (inferred) | | |

The S100 file has five sections. Each starts with an eight-byte label,
a big-endian payload length and four more header bytes. The headers are
at `0x0` (MCU), `0x74C10` (OSD), `0x96C20` (DSP), `0x1D0C30` (D83)
and `0x1F0C40` (Bluetooth), followed after the last payload by 2048 ASCII
zeros. For MCU code, add `0x9D00AFF0` to the file offset and clear the
MIPS16 mode bit when resolving function pointers. For example, the
pointer at `0x481D0` resolves to `D83 B100 cross` at file offset
`0x2B7A0`, and the case-5 pointer at `0x480C4` resolves to `0x48128`.

See [A100 V44 boot and power states](A100_BOOT.md) for both reset paths,
the order of peripheral setup and the LS9 handshake that starts audio.

Findings for the Atmel image:

- **Memory layout.** The image is linked at `0x2800`, confirmed by string
  references and the vector table relocation. The preceding 10 KiB
  (`0x0000`–`0x27FF`) are absent from this image and may contain the
  update bootloader. The vector table has no MemManage, BusFault or UsageFault entries,
  so the core is a Cortex-M0/M0+ (ARMv6-M).
- **Settings block.** User settings occupy 512 words (2 KiB) starting at
  `0x3E800`. They include magic `'Z'`, volume at offset `0x10` (default 20)
  and the [power flags at offset `0x430`](A100_BOOT.md#persistent-settings).
  The [V44 settings map](A100_SETTINGS.md) also covers factory defaults,
  presets and differences between the Atmel and STM32 builds.
- **Likely part.** A 32 KB RAM top, flash starting at `0x0` and a settings
  page near 256 KB fit a 256 KB / 32 KB part. The interrupt table and SERCOM
  layout make it a SAM D20 (see [MCU family](#controller-firmware-image)
  below). Read the chip marking to confirm.
- **Bass Boost depends on a paired subwoofer.** The controller stores the
  flag and logs `FlashA bass_boost`. With a [paired B100](#paired-b100-controls)
  the controller also changes the subwoofer crossover over Kleernet.
  The A100-only measurements above still apply to that configuration.
- **Multi-room JSON.** The builder for group 3 `0x03` also sends `SETSTEREO`
  to the LS9, which confirms the traffic finding in code.
- **Log prefixes.** `DSP20E`, `DSP21E` and `DSPTE` name the three
  [DSP programs](#a100-dsp-chip-and-programs) for one DSP (stereo, 2.1 and
  test). `DSPA` logs the program mode and `DSPD` the amplifier and
  parameter set-up.

**MCU family.** Besides the vector table and the memory layout, the image
references the SAM D2x peripheral map: PORT (40 times), NVMCTRL, ADC, RTC,
WDT, EIC, PM, SYSCTRL, GCLK, the timer block at `0x42002000` and TC5, plus
SERCOM4 and SERCOM5 directly. Two details identify a **SAM D20**, not a D21:

- the vector table has handlers at IRQ11 and IRQ12. On the D20 those are
  SERCOM4 and SERCOM5, the LS9 link and the service console. On the D21
  they would be SERCOM2 and SERCOM3, which the firmware does not use
- the UART code uses the D20 SERCOM register layout: BAUD at `0x0A`,
  INTFLAG at `0x0E`, STATUS at `0x10` and DATA at `0x18`. The
  [emulator](CONTROLLER_REQUIREMENTS.md#verification-in-the-emulator) only
  prints the service console with that layout

On the D20, `0x42002000` is TC0, not the D21's TCC0. With 256 KB flash and
32 KB RAM that makes it very probably an **ATSAMD20J18**. The clock setup
also waits for an external crystal (`XOSCRDY`). An earlier version of this
section concluded SAMD21. The marking still has to be read.

**DSP control interface.** `FUN_0003ae10` writes DSP parameters through
`FUN_0003779c`, a **bit-banged I²C** master:

1. start condition
2. address byte `0x70` (7-bit `0x38`), checked for ACK
3. a 16-bit register address, high byte first
4. the data bytes
5. stop

Parameters are 4-byte words in 5.23 fixed point (`0x00800000` = 1.0). That is
SigmaDSP-style parameter RAM. The boot register sequence identifies an
[ADAU1761-family part](#a100-dsp-chip-and-programs) at 7-bit `0x38`. The
chip marking is still unread.

Every setter exists twice, for two DSP program variants that a type byte
selects. The A100's log lines `DSP20E …` come from one of them.

| Function (log text) | Parameter addresses, variant A / B |
|---|---|
| Volume (`Volume dB`) | `0x08`, `0x88`, `0x8B`–`0x8E` / `0x08`, `0x83`, `0x86`–`0x89` |
| Tone generator (`tone`) | `0x09` |
| Gain trim in dB (`GainAdjust:%sdB`: 20.5, 10, else) | `0x3C`–`0x3E` |
| Gain trim per source (`GainAdjust:%s`: BT, LINE, else) | `0x33`, `0x34` |
| L/R swap (`LR` / `RL`) | `0x41`, `0x42` |
| Stereo / Mono | `0x43`, `0x44` |
| Loudness | `0x89`, `0x8A` / `0x84`, `0x85` |
| Channel (`ch`) | `0x29`, `0x2A`, plus `0x0B`, `0x0C` |
| Delay (`delay`) | `0x3F`, plus `0x16` |
| Mute | `0x182` / `0x125` |
| Volume-cap path | `0x17`, `0x18` |

A replacement controller can drive the same DSP program with these writes.
It can also load a new DSP program to add a real equaliser. The controller
downloads all three stock programs itself, and their filter and parameter
layout is [decoded](#a100-dsp-chip-and-programs). A new program needs the
instruction semantics, which are only partly known.

**Pin map.** Recovered from the PORT register writes (`DIRSET`, `DIRCLR`,
`OUTSET`, `OUTCLR`) in the image. The names come from the code paths that use
each pin, so treat the roles as inferences until a continuity check confirms
them.

| Pin | Role | Evidence |
|---|---|---|
| PA20 / PB17 | DSP I²C SCL / SDA, bit-banged, open drain via the direction register | `FUN_0003779c` start, stop and ACK helpers |
| PB15 / PA12 | Second bit-banged I²C bus to the Kleernet radio module (7-bit `0x40`): **PB15 is SCL, PA12 is SDA** | `IIC write -> …` error logs, `FUN_0003d410`. Clock and data roles from the pin toggle counts in the emulator |
| PA27 / PA28 | Panel I²C bus, bit-banged: SCL / SDA shared by the touch controller (7-bit `0x37`) and the LED driver (`0x54`) | Pin and address table copied to RAM `0x20003A2C` from `0x281C8` (`1B 00 1B 00 1C 00 1C 00 6E A8`); helpers `0x388EC`, `0x351F4`, `0x38424`, `0x3993C` |
| PB08, PA16 | Radio module reset and boot-mode strap | Toggled by `D83 normal` / `download` / `reset` and after role changes |
| PB07 | Labelled speaker enable (`EN_SPEAK`). Also pulsed low for 200 ms during LS9 initialization. Electrical role unconfirmed | `test en_speaker`, `0x3A790` → `0x3DCA0` → `0x3D0B4` |
| PA08 | Amplifier enable | `test amp` |
| PB16 | Probably amplifier mute (`DSPD amp mute`) | Switched at the end of DSP init and around the beep mute sequence |
| PB09, PA04 | Audio input routing: PB09 high for network sources, PA04 high for Analog IN, both low for audio from the Kleernet radio (`selectchannel:D83`) | `0x3A38C`, called from the DSP init per source. Probably an external switch in front of the DSP's serial input. See [inputs and radio feed](#a100-dsp-chip-and-programs) |
| PB14 | Battery charger control: driven low stops charging (`set bat output`), released (input, floating) allows charging (`set bat charge`) | `FUN_0003c9e0`, battery manager |
| PB23 | Power adapter plugged in (`plug`), input | Battery manager at `0x2D570` |
| PB22 | Adapter voltage present (`plug vol`), input. This one decides charging | Battery manager at `0x2D570` |
| PB12 / PB13 | **LS9 link UART** (SERCOM4, TX on PAD0 / RX on PAD1, 115 200 baud, 4 KB receive ring) | Board init `0x34A34` sets port B `PMUX[6]` = `0x22` (function C); `0x3A10C` sets `CTRLA` `0x40100104` and `BAUD` `0xF62B`; the LUCI byte writer `0x3D4B8` writes SERCOM4 `DATA` |
| PA24 / PA25 | **Service console UART** (SERCOM5, TX on PAD2 / RX on PAD3, 115 200 baud, 512-byte receive ring). These are also the MCU's native USB pins | Port A `PMUX[12]` = `0x33` (function D); `0x3A0B0` sets `CTRLA` `0x40310104` and `BAUD` `0xF62B` |
| PA10 | **Battery voltage**, ADC input AIN18 against ground, gain ½, reference ½ VDDANA, averaged, factory-calibrated | `PINCFG` mux on function B; ADC init `0x37E30` writes `INPUTCTRL` `0x0F001812` |
| PB22 | Also a **wake input** (EXTINT6, pull-up, both edges): connecting or removing the adapter wakes the MCU | `PINCFG` = 5 in `0x34A34`; EIC setup in `main()` |
| PA23 | **Wake input** (EXTINT7): pull-up, both edges, enabled as a wake source. Never read otherwise. The source is not identified; the touch controller's open-drain interrupt line is a candidate | `main()` `0x35474` sets EIC `INTENSET`/`WAKEUP` `0xC0`, `CONFIG0` `0x33000000`; the EIC handler `0x3CA04` only clears the flags |
| PA01 + PB30 | Paired outputs. High first at power-up and low in standby while the LS9 remains reachable. The load is unknown | [Standby and resume](A100_BOOT.md#power-transitions) at `0x2F02A` and `0x2F056`, helpers `0x3D458` and `0x3CE04` |
| PA11, PA19, PA03 | Possible supply enables, raised in this order at 100 ms intervals after PA01 and PB30. Loads unknown | Power-on case `0x2EF0C`, helpers `0x3D098`, `0x3D108`, `0x3D440` |
| PA17 | **Probably the Kleernet module supply.** Switched on last, just before the radio driver starts. Switched off together with the radio's boot strap (PA16) and reset (PB08) | Helper `0x3D0D0`, power-on and power-off cases, sleep `0x35548` |
| PA18 | Driven low in both the power-on and power-off cases. Purpose not identified | Helper `0x3D124` |
| PA02 | Switched off for sleep and on at `READY_CHIP_INIT` and on wake | Helper `0x3D428`, callers `0x32B5C`, `0x35474` |
| PA21 | **LED driver enable** (shutdown pin), raised by the LED init before its 1 s wait | Helper `0x3D15C` via `0x3DC4C`, called from the LED init `0x3A9CC` |
| PB06 | Output at boot. Purpose not identified | `0x34A34` |
| PA05 | **Kleernet radio "message ready" line**, active low. Polled every 50 ms; when low the controller reads a message from the radio over I²C | Reader `0x3D958`, caller `0x34040` (`[drv_wireless]: get message %d`) |
| PA09 | **Wired P100 sense.** The on-demand probe raises PA08 and waits 100 ms before reading PA09. The [startup check](A100_BOOT.md#ls9-handshake-and-audio-startup) reads PA09 with PA08 already high and logs `SPEAK_DEC`. | Reader `0x3D968`, callers `0x321C0`, `0x37390`, power case `0x2EFA4` |
| PB00, PB01, PB05 | Input buffer enabled at boot but never read through the port input register. Purpose not identified | `0x34A34` |

**Battery management.** A routine at `0x2D570` runs once a second. It reads
PB23 and PB22 and compares the pack voltage with `batfull`, which defaults to
**12.5 V**. `setvalue batfull` accepts 8.0–14.0 V and saves it to flash. The
code keeps a battery state from 0 to 3. All thresholds below are relative to
`batfull`.

| State | When | Battery byte | Power LED pattern |
|---|---|---|---|
| 2, charging | Adapter voltage appears, or the pack stays below `batfull` − 0.4 V for 5 s | `254` | 8 / 7 |
| 3, full | On the adapter, the pack stays above `batfull` for 5 s. PB14 goes low and charging stops | `255` | 6 / 5 |
| 1, on battery | No adapter voltage | 0–100 | off |
| 0, low | On battery and the charge is below 11 %, unless the pack is above `batfull` − 0.55 V | 0–100 | 3 / 2 |

The two LED numbers come from two indicator routines (`0x39A68`, `0x39AC8`).
Which LED each pattern drives is not known.

The charge percentage is a straight line over 2.91 V:

```text
V > batfull − 0.15 V    → 100
V ≤ batfull − 3.045 V   → 0
otherwise               → (V − (batfull − 3.06 V)) / 2.91 V × 100
```

With the default 12.5 V that is 0 % at about 9.46 V and 100 % above
12.35 V. This fits a three-cell lithium-ion pack. The chief A100 read
12.125 V on its service port, about 92 %. It reported `255` because a full
charge had ended and the pack had not yet dropped below 12.1 V, where
charging starts again.

The state also drives two other behaviours:

- **Sleep after power-off.** The [power sequence](#power-actions-on-v44)
  has separate timers for standby, battery power-off and controller sleep.
  At `0x35548` the controller cuts supply rails and turns bus and UART
  pins into inputs. It logs `Sleep out...` on wake. External interrupt
  inputs include PB22 (adapter voltage) and PA23 (see the pin map).
- **Update guard.** When the LS9 reports update progress (`0x42`, or a
  22-byte `FirmUpg_reb_internet`), the controller saves its settings and
  restarts itself. It skips the restart in the low state.

**Touch keys.** The keys are read by a **Cypress CapSense MBR3** touch
controller (CY8CMBR3108 or 3116 class) on a bit-banged I²C bus at 7-bit
address `0x37`. The evidence:

- At startup (`0x31F24`, log `TK Drv`) the controller reads the chip's
  128-byte configuration from register `0x00` and compares it with a copy in
  the image at `0x3428C`. If they differ, it writes the copy, saves it with
  `CTRL_CMD` (`0x86`) = 2, reads `CTRL_CMD_ERR` (`0x89`) and `CONFIG_CRC`
  (`0x7E`), then resets the chip with `CTRL_CMD` = `0xFF`.
- The copy's CRC-16/CCITT (seed `0xFFFF`) over bytes 0–125 is `0xF7A1`. That
  equals the little-endian value stored at `0x7E`, which is how MBR3 parts
  check their configuration.
- The configuration enables sensors CS0–CS7 (`SENSOR_EN` `0x00FF`) with
  threshold 128 and debounce 3, and sets `I2C_ADDR` to `0x37`.

The scanner (`0x346AC`) reads `BUTTON_STAT` (`0xAA`) and passes the 8-bit
sensor state to three recognisers for taps, holds and swipes. The result is
a key code from `0x00` to `0x23`. `cmd keyvalue N` puts a code into the same
slot, so it acts exactly like a touch. The action table at `0x34874` gives
these codes a meaning:

| Code | Gesture (live) | Action |
|---|---|---|
| `0x01` | Tap Play/Pause | Play/Pause |
| `0x14` | Hold Play/Pause | Power off. Saves settings, tells the partner, logs `power off...`. Not tested |
| `0x13` | (firmware) | Wake (`cmd power 1`) when the speaker is off or in standby |
| `0x03` / `0x21` | Tap + / hold + | Volume up by 2 / by 4, repeated while held (about every 0.3 s, then faster), capped at 100. Release sends `0x03` |
| `0x05` / `0x22` | Tap − / hold − | Volume down, the same way. Release sends `0x05` |
| `0x07` | Tap music key | Next source. Two taps logged `Switch to source:19` (Bluetooth), then `:25` (Analog IN) |
| `0x1A` | Hold music key | Repeats about every 0.7 s while the preset LED blinks (`Led preset ind:7`/`0`). Release sends `0x07` |
| `0x1F` / `0x1E` | Swipe across Play/Pause, left → right / right → left | Next / previous track (logs `next song` / `previous song`) |
| `0x1D` / `0x1C` | Swipe across music key, left → right / right → left | Next / previous preset |
| `0x23` | Internal power-off request | Group 2 `0x4D` value 1 and the battery standby timeout. Joins the `0x14` path at `0x275FA` |
| `0x09`–`0x0E` | Not produced by the panel | Handled, not yet labelled. They involve the source, preset and mute states and may come from `cmd keyvalue` |

All other codes do nothing.

**Previous and next depend on the source (V44 firmware).** The handlers
at `0x27874` (previous) and `0x278D0` (next) use the current source byte
at `0x20001355`, read by `0x3DB48`.

| Controller source | Swipe across Play/Pause |
|---|---|
| 17 in the controller's source byte | Cycle the radio preset index backwards or forwards, wrapping between 0 and 4 |
| 2 (DLNA) or above 30 (includes URL streams on 31) | Send an empty group 2 frame through LUCI `Tunnel Data` to the LS9 |
| 25 (Analog IN) or 30 | Return without sending a play command |
| Other sources | Queue LUCI `Play Control` `PREV` or `NEXT` |

`0x3D600` tests for source 17. Both track and preset swipes then call
`0x39BE8` with `0xFF` (decrement) or `0xFE` (increment). It updates the
adjacent byte at `0x20001356`. The group 2 `0x32` handler at `0x22C04`
logs `tunnel_PLAY_Radio_ID`, sets that same index and selects source 17.
The playback ID for an actual saved preset still needs confirmation.

For the tunnel path, `0x278A4` and `0x278FE` call the frame builder
`0x3A494` with length zero and IDs `0x023E` and `0x023F`. The
port 50007 frames are `00 03 00 02 3E` and `00 03 00 02 3F`.
In the reverse direction
these IDs are **actions**. The handlers at `0x22C9A` and `0x22C5E` can
step the preset or inject key 30 or 31. See the [listener](PROTOCOL.md#watching-track-keys).

**Injected keys act like touches (live, 2026-12-20).** `cmd keyvalue N` puts
code N into the same slot the touch scanner fills. With Spotify playing,
`cmd keyvalue 31` logged `touch ext:31`, `TK A val:31` and `next song`. The
controller sent LUCI `Play Control` `NEXT` and Spotify skipped. `keyvalue 30`
did the same with `previous song` and `PREV`. One injected key gives exactly
one key event. The Home Assistant integration uses this for the media
player's next/previous buttons.

**URL playback (live, 2026-12-20, V44 / LS9 V3957).** During a silent
MP3 started with `cmd url`, injected keys 31 and 30 produced the same
USB logs as on Spotify. Each key sent one empty frame to each persistent
port 50007 connection, including an independent listener. The clip kept
playing. See [capture details](PROTOCOL.md#watching-track-keys).

The LS9 and controller use different source IDs here. On the transition
from AirPlay, USB logged `Switch to source:17` and LUCI `0x0A` and `0x32`
reported 17. On both runs, PlayView also reported 17 while the group 2
`0x3D` playback reply reported 31. A LUCI source of 17 alone cannot
identify preset playback. The ASCII handlers explain the distinction.
`cmd url` writes 31 at `0x205D4` and `cmd source preset` writes 17 at
`0x202BA`, both to `0x20001355`. The LUCI `Current Source` handler stores
its value separately at `0x20000032`.

**Sensor layout (live, 2026-12-20).** The panel has four round keys. The
Play/Pause and music keys each have a swipe pad on either side. The preset numbers
1–5 are LEDs, not keys. They show presets and, for 2 s after a volume change,
the volume (`Led preset ind:14`).

| Sensor bit | Pad |
|---|---|
| `0x01` | Play/Pause key |
| `0x02` / `0x08` | Left / right of Play/Pause (swipe pads) |
| `0x04` | + |
| `0x10` | − |
| `0x40` | Music key (source, presets) |
| `0x20` / `0x80` | Left / right of the music key (swipe pads) |

The recogniser at `0x2ACB8` turns a run across `0x02`→`0x01`→`0x08`
(or back) into next/previous track, and `0x20`→`0x40`→`0x80` (or back) into
next/previous preset. This matches the `((☝))` symbol in Revox's panel
diagram for "Vor / Zurück" and "Presetauswahl". Double and triple taps do not
reach these codes: touches less than about 200 ms apart merge into one key.

**LEDs.** The panel LEDs are driven by an **IS31FL3218 / SN3218-class**
18-channel PWM LED driver on the controller's second bit-banged I²C bus
(bus 1). The bus table in the data section (`0x281C8`) gives both "buses" the
same pins, PA27 (SCL) and PA28 (SDA), and the addresses 7-bit `0x37` (touch
chip) and `0x54`, the fixed address of these drivers. So the touch chip and
the LED driver share one bus. The register writes match the chip: `0x00` = 1 (out of
shutdown), `0x01`–`0x0C` = 12 PWM values, `0x13`–`0x15` = channel enable
bits, `0x16` = update latch, `0x17` = reset (`0x3C334`, `0x3D270`,
`0x3D3F8`).

| PWM channels | Indicator | Set by |
|---|---|---|
| 1–3 | Status/source LED (RGB), group 2 | `src ind` (`0x2E27C`, 13 patterns) |
| 4–8 | Preset LEDs 1–5, group 1 | `preset ind` (`0x2C7B8`, 15 patterns). Pattern 14 is the volume bar, 7 the blinking preset choice |
| 9–11 | Battery/power LED (RGB), group 0 | `power ind` (`0x313A4`, 11 patterns) |

A fourth state (group 3) stores a value but does not write the frame. The
pattern setters only choose a colour from a table and a mode. A timer task
(`0x2FB94`) then animates each group: steady, blink N times with a set
period, or fade (brightness ramped in floating point) through `0x32C84`,
which fills the frame. `0x345C8` picks what is shown by power state:
- **off:** only the battery pattern
- **standby:** preset pattern 1, source and power LEDs off
- **on:** the source and preset state machine (`0x2EC24`) plus the battery pattern

**Kleernet band setting.** The app's wireless band (group 2 `0x9B`, shown as
`D83Fre` in the Kleernet JSON) is stored as `D83Fre` + 10. The setter
(`0x37424`, log `D83 fre set:%d`) then writes register `0xCD`:

| `D83Fre` | Stored | `0xCD` |
|---|---|---|
| 0, automatic | 10 | 5 or 6, chosen from the Wi-Fi channel |
| 1, 2.4 GHz | 11 | 4 |
| 2, 5.2 GHz | 12 | 5 |
| 3, 5.8 GHz | 13 | 6 |

It is re-applied whenever the radio reports a new firmware version, for
example after a reset.

**Kleernet radio control.** The radio module ("D83", firmware V3) is a
register-style I²C slave at 7-bit address `0x40`. Each write is
`[register][data …]`.

| Register | Data | Use |
|---|---|---|
| `0xCE` | power level 0–5 | RF power (`rf power %d`) |
| `0xCA` | `1` or `0`, then `0x1E` | Radio role: 1 = MU (secondary), 0 = CU (chief). Followed by an 800 ms wait and a radio reset. [Radio side](D83_RADIO.md#host-interface) |
| `0xCD` | band code | Frequency band: 4 = 2.4 GHz, 5 = 5.2 GHz, 6 = 5.8 GHz. Set from the app's wireless band setting, or from the Wi-Fi channel in automatic mode (below). |
| `0xC1` | `1`, `4` | Start pairing. The chief takes [position 4](D83_RADIO.md#what-the-a100-sends) from the second data byte. `0xC1 0x00` stops pairing |
| `0xC2` | none | Unpair: the radio resets its link identifier to the default |
| `0x10` | `[length] 0x0F [type] [payload …]` | Application message to the partner. Type 1 carries the settings sync, for example B100 gain and cross after a group 3 set. Type 2 carries an A100 info block (`D83 A100 default tx`). |

**Partner messages.** An outgoing message is written to register `0x10` as
`[length] 0x0F [type] [sub] [payload …]`. Type 2 addresses a partner A100,
type 1 a B100 subwoofer. Messages of length 12 or more start their payload
with the sender's 9-byte ID (serial number). Builders: `0x301B0` (type 2),
`0x31DD0` (type 1).

The controller rebuilds the [partner records in RAM](A100_SETTINGS.md#pairing-records)
after startup. The D83 has separate nonvolatile storage for link IDs and role.
The radio's own firmware, its pairing exchange and the `? A3`/`A4` report
payloads are reconstructed in [D83 Kleernet radio firmware](D83_RADIO.md).

| Type | Sub | Log | Purpose |
|---|---|---|---|
| 2 | `0xFF` | `D83 A100 default tx` | Announcement with ID |
| 2 | `0x01` | `D83 A100 all.` | Full info block (length 28) |
| 2 | `0x02` | `D83 A100 clear coco` | Sent when the partner's ID differs from the one in RAM |
| 2 | `0x03` / `0x04` | `D83 A100 mute` / `unmute` | Follows play/pause (live: dozens of times in the captures) |
| 2 | `0x07` | `D83 A100 name:%s` | Speaker name |
| 2 | `0x09` | `D83 A100 DSP:%d` | DSP setting |
| 2 | `0x0A` | `D83 A100 battery:%d` | Battery byte |
| 2 | `0x0B`, `0x0C` | — | One value each (`0x0B` carries the volume, see below) |
| 2 | `0x0D` | `D83 A100 standby` | Standby |
| 1 | `0x01` | `D83 B100 get all info` | Request the B100's info |
| 1 | `0x02` | `D83 B100 clear coco` | As above |
| 1 | `0x05`, `0x06` | `D83 B100 cross` | Crossover and phase respectively |
| 1 | `0x07` | `D83 B100 name:%s` | Name |
| 1 | `0x08` | `D83 B100 gain` | Gain |

Incoming radio data is fetched when PA05 goes low (`0x34040`) and starts with
`?` or `0x0F`:

- **`?` status reports** (`0x3F`, then a sub byte): `0xA1`, `0xA2` and
  `0xA7` update status bytes, among them the radio firmware version
  (`D83 version:%d`). `0xA3` and `0xA4` run the pairing and link handlers.
  Those log `D83_pairing...Position:%d`, `D83_pair_success`, `D83_pair_stop`,
  `D83_link_ok` and `[drv_wireless] CU link lost` / `MU link lost`. CU
  (central unit) is the chief, MU the secondary.
- **`0x0F` partner messages** (`0x2A8D0`), type 2 from a partner A100:
  - Sub `0x01` brings its ID and 15-character name. If the ID matches the
    cached partner, or the cache is empty, the controller keeps it and answers
    with subs `0x09`, `0x0C` and mute or unmute. Otherwise it answers `0x02`.
  - Sub `0x0A` stores the partner's battery byte, which the multi-room JSON
    reports.
  - Sub `0x0B` brings the partner's volume, which the controller applies
    (`D83 MU trans Volume1:%d`).
  - On a secondary, a 14-way table handles the chief's commands.
- **`0x0F` partner messages, type 1 from a B100:** sub `0x01` brings its ID,
  12-character name, radio version and settings (`B100:D83 ver %d`,
  `B100:name %s`).
- **`0x0F` type `0x10`:** stores a value of 1 or 2.

The radio carries the audio and these small messages between the chief A100,
a partner A100 and a B100. Messages are resent up to ten times while the
write fails. A replacement controller has to keep this protocol to stay
compatible with stock partners.

**Service shell.** A command table at `0x1EBB8` maps `help`, `?`, `libre`,
`getvalue`, `setvalue`, `D83`, `led`, `reboot`, `test`, `standby`, `DSP` and
`cmd` to handlers. The help texts include:

- `DSP delay value(1-3841)`, `DSP stereo value(0-1)`, `DSP LR value(0-1)`,
  `DSP 2_1` / `DSP 2_0`, `DSP Tone:%d`
- `D83 set-sub volume(0-63) crossover(0-63) phase(0-63)` (shell-only limit, see [paired B100 controls](#paired-b100-controls)), `D83 fre (0:5258;…)`,
  `position`, `download`, `reset`
- `test amp`, `test en_speaker`, `test watchdog`, `test clearpara`
- `setvalue SN`, `setvalue name`, `setvalue batfull (float:8.0-14.0)`
- `libre set/get <box>`, e.g. `libre set 208 WRITE_netif,wlan0`

**The shell runs on the service USB port** (FTDI, 115200 8N1, lines ending
in CR LF). It was confirmed on 2026-12-20 after replugging the cable. `help`
lists the eleven commands. `getvalue` prints battery voltage (12.126 V on the
chief A100, which suggests a three-cell lithium pack), serial number, name,
LS9/MCU/D83 versions (V3957 / V44 / V3), error counters, `powerflag`,
`playstat` and source flags, plus SSID, IP and MAC addresses. Both commands
only print. `DSP` without arguments prints its usage. Commands such as
`test clearpara`, `D83 download`, `setvalue` or `reboot` change state.

**DSP "tone" is the beep generator, not an equaliser.** `DSP tone <n>` stores
the value and, depending on a DSP type byte, writes DSP parameter address
**9**: `00 80 00 00` (`0x00800000`, 1.0 in 5.23 fixed point) when on and zero
when off. **Switching it on plays a continuous single tone.** On 2026-12-20 the
listener identified it as the same tone the A100 repeats in Kleernet pairing
mode and other status modes. So parameter 9 gates the DSP's built-in tone
source. The 4-byte 5.23 format is typical of Analog Devices SigmaDSP parameter
RAM, which fits the [ADAU1761-family](#a100-dsp-chip-and-programs) register map. The other caller enables the tone
only after capping the volume at 20, consistent with status beeps. The DSP
initialisation (`FUN_00037098`) sets tone 0, applies the stored L/R and stereo
settings and volume. It then sets the **912-sample delay for network
sources**, 0 for source 30 (audio from the Kleernet radio), and switches the line channel for Analog IN
(source 25). The A100 has no bass or treble stage in its stock control path.
The network protocol exposes no tone
command. The shell is the only stock way to change it.

**Getting the controller image** is now solved for the application. The
10 KB bootloader at `0x0` is not in any update file. Reading it needs the MCU's
debug port (SWD), and the chip may be locked.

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

The firmware shows that the controller sends zero CRCs
([send side](#what-the-controller-sends-to-the-ls9)). A logic-analyser
capture of the real UART would still confirm the byte layout on the wire.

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

## Related platform: Harman Kardon Invoke

The Harman Kardon Invoke ("Podium", 2017) uses the same platform. Like the
A100, it pairs an amplifier board with a Libre compute daughterboard, here an
LS9ADAC11DBT. Three community projects document it:
[coggy9/HKHacking](https://github.com/coggy9/HKHacking) (hardware, flashing
mode, GPL and kernel source releases),
[CaramelKat/PodiumFlashing](https://github.com/CaramelKat/PodiumFlashing)
(image tools and the Marvell flash kit) and
[jryruegas92/hk-invoke-arm-flasher](https://github.com/jryruegas92/hk-invoke-arm-flasher)
(the USB boot protocol). The comparison below used their published files and
read-only dumps of the chief A100. Nothing was flashed or booted.

### Shared firmware container

The Invoke's `83_IMAGE` and the A100's `83_IMAGE_NETWORK` share the magic
`f1 a3 ad d2` and the region table that PodiumFlashing parses.

```text
header   64 bytes; region count at byte 28; A100 build number (3957) as u32 at byte 8
region   64 bytes each: name[16], size u32 @16, CRC32 @24,
         start block u16 @40, block count u16 @44 (128 KiB NAND blocks)
payload  back to back; on the A100 directly after the table (byte 192),
         on the Invoke image from byte 640
```

Both declared A100 payloads pass CRC32 and match the corresponding
prefixes of the saved partitions. The sizes below are partition capacities.
The `bootimgs` payload ends at `0x840200` within `mtd7`. The remaining
bytes include 1,532 bytes other than `0xff` on this unit. Keep the
[complete per-device backups](LS9_USERSPACE.md#backup-inventory).

| Region | NAND block | Offset | Size |
|---|---:|---:|---:|
| `bootimgs` | 129 | `0x01020000` | 10 MiB |
| `rootfs` | 289 | `0x02420000` | 40 MiB |

These offsets match the A100's `/proc/mtd`. The Invoke image carries nine
regions, including `block0`, both bootloaders, `tz_en`, `bsl` and `app`, at a
different layout. Its 90 MiB `rootfs` starts at block 329. **Never write an
Invoke image to an A100.**

### Shared boot signing

Marvell boot objects start with `01000000 37c2xx13`, a word that is constant
per object type (`1` or `0xb033`, so not a size) and a 32-byte field. That field stays fixed while the code after it changes between builds,
so it is probably a key identifier.

| A100 location | Same 44-byte header as | 32-byte field starts |
|---|---|---|
| `block0` (`mtd0`) | the Invoke's `block0`, **byte-identical** | (no signed object) |
| pre-bootloader (`mtd1`) objects | Invoke USB `bcm_erom.bin.usb` | `6eafe7a1…` |
| pre-bootloader (`mtd1`) objects | Invoke USB `sysinit.img` and `bootloader.img` | `9d8cfdf8…` |
| pre-bootloader (`mtd1`) objects | Invoke USB `drm_erom.img` | `1abbb0b9…` |
| post-bootloader (`mtd2`), kernel image (`mtd7`) | Invoke post-bootloader and kernel image | `683db813…` |

The bodies differ, so none of the Invoke files appears verbatim on the A100.
Every boot stage carries the same key identifier on both products, so the
A100's SoC very probably accepts boot objects signed for the Invoke and the
reverse. That is an inference. Neither device verified it.

### Encryption of the boot stages (2026-12-23)

Each signed object was tested on the A100's own partition copies: entropy per
64 KiB, a chi-square test of byte frequencies (cipher output gives 255 ± 23,
compressed data is far less uniform), the correlation of neighbouring bytes,
and a search for known formats (zImage, uImage, gzip, Android boot, FDT).

| Stage | Partition | Body | Plain parts |
|---|---|---|---|
| First stage (`bcm_erom`, key `6eafe7a1…`) | `mtd1` | uniform after its first 4 KiB | A boot descriptor table at `0x200` lists offset and size of each following stage (`0x3400`/`0x6C00`, `0xA000`/`0x6800`, …). Two descriptor blocks at `0x400` and `0x800` each hold a 32-byte digest |
| Loader stage (`9d8cfdf8…`, 16 copies) | `mtd1` | chi-square 256 | header only |
| `drm_erom` (`1abbb0b9…`) | `mtd1` | chi-square 269 | header only |
| Post-bootloader (U-Boot, `683db813…`) | `mtd2` | uniform up to about `0x3C44C`, then zeros and 14 KiB of further uniform data | header only |
| Kernel (`683db813…`) | `mtd7` at `0x20000` | chi-square **255** over 4.85 MB, neighbour correlation −0.0009 | header only |
| Trusted components | `mtd5` | chi-square 262 over 1.1 MiB | a different header (`dec00204`) |
| Initrd | `mtd7` at `0x4E0000` | plain gzip (chi-square 111 413) | **no signed-object header** |
| Image table | `mtd7` at `0x0` | — | Kernel load address `0x02008000`, object and initrd sizes, initrd load address and the command line including `root=/dev/mtdblock9 rootfstype=squashfs rw root_part_name=rootfs init=/sbin/init` |

Both saved slots and the network update carry those arguments. The
`rw` token in the header does not make the running SquashFS writable.
The [offline boot replay](LS9_BT_ROLLBACK.md#offline-ls9-boot-replay)
checks the three initrd inventories and the root filesystem's
`/sbin/init` symlink.

Every code stage, U-Boot and the kernel included, appears encrypted, and each
carries the same object header with its presumed key identifier. A self-built kernel
the stock chain accepts would need the encryption key (inside the SoC) and the
signing key (Marvell or Libre). U-Boot cannot be analysed statically either,
because it is encrypted. Its behaviour, including whether its RAM boot
(`bootm`, as in the Invoke kit's `79_IMAGE`) checks signatures, can only be
seen by running it through mask-ROM USB boot, or from its decrypted copy in
the running speaker's RAM.

The initrd and the image table sit outside the signed kernel object and are
not encrypted. The table holds no digest. Whether the encrypted kernel object
carries a hash of them is unknown, and testing it would mean writing `mtd7`,
which needs proven USB recovery first.

Neither is likely to control early userspace. The stored initrd looks like
a leftover Marvell upgrade environment with a 2.6.35 module and no `/init`.
The running kernel's command line differs from the stored one: it adds
`console=ttyUSB0`, replaces the `mtdparts` layout (stored: 1 MiB `fw_stat`
and no environment partitions) and names an initrd of `0x13a9d4` bytes at
`0x2a00000`. The stored gzip stream is `0x345348` bytes and the header
words after that size are `0x400000` and `0x1c08000`. Something before
Linux, presumably the bootloader, rewrites or replaces these values. The
plain partition table inside `mtd1` at `0x1F000` has the same older layout
as the header.

The kit's RAM-boot kernel `81_IMAGE` is an ordinary unencrypted uImage
(`Linux-3.8.13-mrvl`). That supports unsigned RAM boot on the comparison
platform only.

### Stock update path (BSL)

`mtd11` (`bsl`) is a plain SquashFS dated 2020-12-09. It holds the stock
offline updater, which was not exercised here.

1. `library_fw_update.so` checks each container region's CRC32, copies the
   regions to `/lsync/images/` and marks `fw_stat` (`mtd12`) as update
   required. Its RSA check (`ShaRSAVerify`) is called only from the Cast
   package verification.
2. When `bsl` boots, `/etc/init.d/rcS` mounts `mtdblock16` and
   `mtdblock10` and starts `/bin/bsl`. It writes each listed file to the
   named partition without any signature or checksum check of its own.
3. On success `bsl` sets the post-update word at `fw_stat` offset `0x18`
   and reboots. `firstboot` then runs `copy_firmware`. If staged data
   exists in `/system/chrome/app_rwdata`, it removes `/lsync/FENV.bin`,
   `/lsync/web` and other directories before copying the new ones.
4. On failure `bsl` records the error in `fw_stat` and exits without
   rebooting. Its `inittab` keeps a shell on the console.

The saved `fw_stat` lists `bootimgs` and `rootfs`. No userspace file names
`bootimgs_B`, and `mtd3` and `mtd6` are erased. How the bootloader selects
`bsl` is hidden in its encrypted code. `bsl` is an installer for staged
files. It has no stored fallback image and no known external trigger.

### What this means for recovery

The Invoke recovers from a bad flash through the SoC's mask-ROM USB boot,
which cannot be overwritten.

1. In service mode the SoC enumerates as USB `1286:8174`, interface subclass
   `0xFF`. The host sends `bcm_erom.bin.usb` raw on bulk OUT `0x01`.
2. The device re-enumerates and requests files with `i*m*g*r*q*` plus a type
   byte on interrupt IN `0x82`: `0x02` `sysinit.img`, `0x03`
   `bootloader.img`, `0x05` `drm_erom.img`, otherwise `<hex>_IMAGE`. Each file
   goes out with an 8-byte header (u32 size, four zero bytes) in 1 MiB chunks.
3. U-Boot's console runs over interrupt endpoints `0x82`/`0x02` with the
   prompt `MV88DE3100|>`. `l2nand 83` writes `83_IMAGE` to NAND. The kit's
   `79_IMAGE` script instead loads a kernel (`0x81`) and ramdisk (`0x82`) into
   RAM and boots `init=/bin/sh` without touching NAND.

### A100 USB boot evidence

On 2026-12-31 the A100 with V44 and p3957 showed two separate USB
connections. The diagram shows the running topology. Physical component
locations and any factory routing switch remain unknown.

```text
Mac USB host
  └─ Rear service port → FTDI 0403:6001 → V44 service console
                                            │
                                       LUCI UART
                                            │
                                LS9 (ttyS0, 115200 baud)
                                            │
                                berlin-ehci, one root port
                                            │
                                XR22800 hub 04e2:0800
                                ├─ 1-1.1  04e2:1300  Ethernet (eth0)
                                ├─ 1-1.6  04e2:1100  I²C (HID)
                                └─ 1-1.7  04e2:1200  EDGE (HID)
```

The [Revox manual, p. 6 of the PDF](https://www.hifi-regler.de/fm/products/revox/downloads/revox_a100_bedienungsanleitung.pdf#page=6)
identifies the rear socket as a factory service port. The live USB sysfs
paths and driver bindings show the LS9 acting as host at 480 Mbit/s.
The [XR22800](https://www.maxlinear.com/product/interface/bridges/usb-ethernet-bridges/xr22800)
reports seven hub ports but implements three downstream functions. The
unused port numbers do not establish that there are four available sockets.

**What the board evidence supports**

| Evidence | Finding |
|---|---|
| Libre LS9 user guide 3.3.1, FCC exhibit 2974256, p. 11, figures 2-1 and 2-2 | For v1.0, the USB boot button is on the evaluation carrier. For v1.1, the callout points to the blue module near the edge beside the flash. The separate Setup button is on the carrier. Page 15 describes holding the designated boot control at power-up with the EVK USB connection. |
| 2017 LS9-AC11DBT FCC exhibits 3586807 and 3586810, report CCISE170709401, pp. 36–38 | The exterior shows a shield and three antenna connectors. The internal view shows `SW1` near the flash under the shield, and an `SW2` marking near the antenna side. No function is assigned to either in the photographs. These are module samples, not photos of the A100 carrier. |
| [LS9 datasheet v2.3, pp. 11–17](https://fcc.report/FCC-ID/2ADBM-LS9-AC11DBT/3586795.pdf#page=11) | Two opposing 70-pin connectors. Figure 6.1-2 is the **bottom** view. J1 carries USB VBUS, DP, DM and ID on 17, 21, 23 and 67. Pin 11 is reset. No named USB boot-select signal appears in either connector table. Neither reset nor ID has been verified as a boot selector. |
| Live readback and CRC-checked factory templates | `HardwarePlatform`, `ro.product.board` and `ro.boot.hardware` agree on `LS9AC11DBT`. `Hardware_version` and `Model_num` both read `LS1.5`. The ATMEL A100, ST32 A100 and S100 templates share those values. They cannot select a board diagram. |

**Closed-unit cross-check.** [Libre's EVK block diagram, figure 8-1](https://fcc.report/FCC-ID/2ADBM-LS9-AC11DBT/3586795.pdf#page=19)
shows three distinct paths. USB 2.0 connects directly to the module.
The USB Type B socket goes through an FT232RL serial bridge and a UART
selector. The reset switch drives a MAX811 reset supervisor. The
[EVK guide, figures 2-1 through 2.1-1](https://fcc.report/FCC-ID/2ADBM-LS9-AC11DBT/2974256.pdf#page=11)
also shows a separate bridge board. None of these drawings describes
the Revox carrier.

With the antenna connectors aligned on the right, the v1.1 photo places
the labeled button near the bottom edge beside NAND. The 2017 sample
places `SW1` farther inboard between the flash and Marvell packages, under
the shield. The area marked `SW2` beside the antenna trace has no obvious
pushbutton. Neither location establishes the boot switch on a production
A100. The revision-specific EVK photo cannot identify one by position.

After recovery, the A100 still reported UART0 at `0xF7FC9000` as 16550A,
UART1 at `0xF7FCA000` as unknown, and the same XR22800 hub below
`f7ed0000.usb`. This is consistent with the [revision 1.2 UART assignment](#ls9-ac11dbt-connector-j1).
It does not establish a board revision or a path from the external
FTDI socket to the module's OTG interface.

**Linux and boot USB are separate observations.** The boot arguments
name `ttyGS0`, `ttyS0` and `ttyUSB0`. Only `ttyS0` appeared in
`/proc/consoles`. The other two had neither device nodes nor tty class
entries. Stock `init.rc` lines 80–86 reference a Linux gadget called
`MRVL USB SDK` with product ID `0d02`. The corresponding Android USB
and UDC sysfs classes were absent. This does not establish a working
device connection or a boot-ROM ID.

**Next physical evidence.** Look for an existing service drawing or
board photos identifying the LS9 revision, carrier revision, boot control
and the routing between J1, the hub and any factory connector. A direct
device-mode connection and the designated power-on control both need
verification on this assembly. Do not infer a wiring procedure from EVK
photos, bridge pins, drive VBUS or use the speaker's reset controls to
try to enter boot mode. Keep the battery-powered unit closed until a
qualified service inspection is available. The [passive Mac watcher](LS9_BT_ROLLBACK.md#passive-usb-enumeration)
can observe enumeration without transferring a boot image.

For an A100 recovery set, prefer the A100's own boot objects from its
`mtd1`, not the Invoke files. The Invoke kit's `99_IMAGE` is documented as
permanently bricking the device. Never use it.

The [backup inventory](LS9_USERSPACE.md#backup-inventory) records what
has been verified and which live partitions are still missing.

### A100 rear button

**Treat a brief press as a factory reset on V44/p3957.**
The [manual, p. 6](https://support-revox.de/download/166/studioart-a100-english/1249/en-user-manual-studioart-a100_v1-8m2.pdf#page=6)
describes retaining settings. The test unit has an unlabeled pinhole
obstructed by the service plug. Do not use it as an LS9 boot button.

* With power connected, [unplugging USB alone](LS9_BT_ROLLBACK.md#passive-usb-enumeration)
  left the temporary player clock and stock controls running.
* During one brief press with USB disconnected, the network player
  stopped responding. The FTDI adapter was absent for about 25 seconds.
  After reconnection only the normal service interface returned. The
  controller reported `LS9 Reboot OK`, volume 20 and amplifier unmute.
  The original identity and stock Bluetooth mode were briefly readable
  twice over LUCI, then the original address stopped responding again.
* Standalone `getvalue` showed a default-style name, empty SSID and no
  valid IP address. These are controller observations. The `powerflag`
  print at `0x324AE` reads `0x20001BC7`, distinct from the main state
  byte at `0x20000151`. It cannot by itself establish shutdown.
* Wi-Fi had to be set up again. After setup the controller reported an
  empty KleerNet `paired[]` array. The original name and address returned
  but the old identity check failed. Two reads over the physical service
  link and two over the network agreed on a changed LS9 UUID. Firmware
  p3957 and `BT_CONTROLLER=3` were unchanged. Keep the old baseline
  and verify the physical unit before recording a new one.
* After normal power-on and network setup, SSH was restored for the
  current boot. The Linux boot fingerprint changed. A temporary ARM
  player passed its probe, in-memory self-test and three clock reads.
  During manual re-pairing, group 3 `0x03` went from empty to A100
  and then A100 plus B100. Both entries had IDs. The controller reported
  volume 20. Even after re-pairing, legacy LUCI volume query `0x40`
  timed out despite a successful subscription and working settings reads.
  [Overlapping LUCI connections](PROTOCOL.md#volume-replies-with-multiple-connections)
  reproduced the failure. Five consecutive stock checks passed with a
  single local subscriber, and two more passed after the controlled
  reproduction on the same Linux boot.

An earlier press on 2026-12-23, held for ten seconds while power was
connected, ended differently. The controller's name and Loudness setting
returned to defaults, but the LS9 rejoined Wi-Fi with its old name. The
cause of that difference is unknown.

The 2026-12-31 sequence is consistent with the [delayed V44 factory reset](A100_BOOT.md#recovery-paths).
The cable gap hid the initial reset cause. Neither the factory command
nor a boot-ROM USB device was captured. A normal handshake does not
establish that settings survived. No boot image was transferred.

### Factory settings file

`/lsync/FENV.bin` on the A100 uses the format PodiumFlashing documents.

```text
"FENV", u16 body length, 2 bytes, u32 CRC32 of the body,
body = repeated [item id][value bytes]\0
```

Its CRC verifies. It holds factory values for 254 `LibreEnv` items, with the
same IDs as the live store (`0x10` `hostpresent`, `0x61` `HOST_BAUDRATE` and
so on). The raw `fenv` partition on this unit is erased. The file matches
the template in the A100 update image. If it cannot be opened, `LibreEnv`
falls back to `/caldata/FENV.bin` in the root filesystem, which sets
`hostpresent` to 0 and would disable the controller link.

### GPL and kernel source

HKHacking links two Internet Archive items. The partial GPL release
(`HK-Invoke-source-disclosure`, MD5 `c04d58d5…`) holds only stock upstream
userland: glibc 2.23, BusyBox, ALSA, GStreamer 1.10, PulseAudio and similar.
It has no U-Boot, kernel or Libre-specific code.

The kernel source (`invoke-kernel`, `Invoke-kernel.tar`, MD5 `688a23bd…`) is
the Marvell Berlin Linux **3.8.13** tree, the same version as the A100's
`3.8.13-mrvl`. The A100 kernel reports build `#933 SMP PREEMPT`, compiled by
Libre on 26 January 2022, and exposes no `/proc/config.gz`.

| Part of the tree | Finding | A100 relevance |
|---|---|---|
| `arch/arm/boot/dts/berlin2cdp-a0-acast.dts` | "Marvell ACast board based on BERLIN2CDP-A0". Shared memory at `0x0EE00000`, PG868 PMIC at I²C `0x19` | Same as the A100's live devices. BG2CDP A0 is the 88DE3006, and "ACast" matches the A100's `usb_host_port_num=acast-default` and Libre's USB-boot package name. The A100's WM8904 and crypto chip are not in this file, so Libre's LS9 board file is not published. |
| `arch/arm/configs/berlin2cdp_a0_amp_acast_defconfig` | Matching kernel configuration | Starting point for a rebuilt LS9 kernel |
| `drivers/tty/serial/8250/8250.c`, `drivers/tty/tty_io.c` | `serial8250_rx_chars()` copies **every received byte of any 8250 UART** into a global 1300-byte buffer `readLuciData`, in interrupt context, without a bounds check or locking. `ioctl(0x1234)` on **any** TTY returns a 2-byte little-endian count followed by those bytes, then resets the count. | Explains why `luci_service` polls `ttyS1`, which has no hardware, every millisecond. If polling stalls while more than 1300 bytes arrive, kernel memory is overwritten. A replacement stack should read `ttyS0` normally. |
| `sound/soc/berlin/marvell-wm8904.c` | Machine driver for `marvell,wm8904-audio`: I²S, normal polarity, codec as bit/frame-clock slave (`CBS_CFS`, the SoC drives BCLK/LRCLK). The only route is a "Speaker" widget fed from the WM8904's **headphone outputs** HP_L/HP_R. `hw_params` does nothing. | The A100's "Libresnd wm8904" messages come from a later variant of this driver. It suggests the analog headphone outputs, not the line outputs, feed the downstream stage. |
| `sound/soc/berlin/{pcm,playback,capture,aio,avpll}.c`, `marvell-i2s.c` | `snd_berlin` PCM on the Berlin audio-out data hub. The I²S CPU DAI is a renamed Ralink `mt7620-i2s` stub. 8–192 kHz. | Source for the audio path a replacement LS9 image would need |
| `arch/arm/mach-berlin/modules/` | Wi-Fi/Bluetooth drivers for the 88W8887 (`wlan_sd8887`, `bt_sd8887`), I²C, GPIO, shared memory, GPU and fast-logo modules | Most of what an open LS9 image needs, apart from binary firmware blobs |

Two limits remain. The kernel in the A100's `bootimgs` carries the same
signed-object header as the post-bootloader, so the boot chain probably checks
it. A self-built kernel would then only run if U-Boot boots unsigned images
from RAM, as the Invoke kit's `79_IMAGE` script does with `bootm`. And the
LS9's userland (`luci_service`, AirPlay, Cast) is closed. The current plan
keeps both and adds [software on stock LS9 Linux](LS9_USERSPACE.md).

## Open firmware options

### Encore: open firmware for the Invoke's LS9

[ScottNorton/Encore](https://github.com/ScottNorton/Encore) (GPL-3.0) replaces
the Invoke's LS9 software with one statically linked Rust binary. It provides
Spotify Connect via librespot, Bluetooth A2DP (aptX HD, aptX, SBC), multi-room
groups, MQTT for Home Assistant, a WebAssembly dashboard, OTA updates and a USB
RNDIS recovery link. Its documentation records three facts that apply to the
A100's identical LS9 platform.

- **Only `rootfs` is replaced.** Encore keeps the stock bootloader, the
  AES-encrypted and RSA-checked kernel and Android-style init. The squashfs
  root filesystem is not signature-checked. The A100 boots the same way
  (`root=/dev/mtdblock9 rootfstype=squashfs`, no verity), and its rootfs
  already has `flash_image` and `usb_update`. Whether a replacement root
  filesystem boots on the A100 remains unverified.
- **A newer kernel through kexec.** The stock kernel loads unsigned modules.
  Encore loads a `kexec` module (amonakov/kexec-module, `vermagic` must match)
  and starts its Linux 6.1 port from the running stock kernel. The A100 also
  loads modules at runtime (`tzdd`, `mlan`, `sd8xxx`), so the same route should
  work with a module built for `3.8.13-mrvl`.
- **Shared parts work as on the A100.** ALSA output at 48 kHz `S32_LE`, the stock
  `wpa_supplicant` and `servicemanager`, the 88W8887 single-radio limits and
  `/lsync` persistence all match what we measured on the A100.

The hardware layer does not transfer. Encore's `mcu/` subsystem talks I²C to
the Invoke's MCU (`0x36`), IO expander (`0x20`) and DAC (`0x4C`) and uploads code
to an ADSP-21489 SHARC over SPI. On the A100, volume, DSP, Kleernet, keys, LEDs
and battery all sit behind the controller on the LUCI UART. An A100 port would
replace `mcu/` with a host-link backend. That backend would:

- read `ttyS0` normally instead of using the `ioctl 0x1234` hack,
- acknowledge each controller frame,
- answer the boot handshake and `Tunnel Start`,
- send the controller the port 50007 commands in our protocol tables.

### Trade-offs for the A100

| Route | Keeps | Loses or needs |
|---|---|---|
| **Stock LS9, new controller firmware** | AirPlay 2, Google Cast and the **official** Spotify Connect. The LS9 ships Libre's `spotify` / `spotifySingleSpk`, and Libre is an approved Spotify integrator. | A controller image, recovery for the controller, and the full controller contract from this page |
| **Stock LS9 plus added services** | Everything stock, plus whatever runs alongside `luci_service` | 40 MiB rootfs (the Invoke has 90 MiB), glibc 2.27 userland |
| **Encore-style LS9 rootfs** | An open, auditable network stack | AirPlay, Cast and DLNA, which Encore lists as wanted but missing. Needs the host-link backend above, which must send the messages in [What the controller does with LS9 messages](#what-the-controller-does-with-ls9-messages). |

USB detection alone cannot demonstrate recovery. Follow the
[recovery checklist](LS9_USERSPACE.md#before-any-flash-trial) before
testing a custom image.

### Spotify: librespot or Soloist

Encore uses [librespot](https://github.com/librespot-org/librespot) 0.8, a
reverse-engineered client it can build in and redistribute. Spotify now also
offers [Soloist](https://developer.spotify.com/documentation/soloist), an
official headless Spotify Connect player for personal and DIY use. Per the
[getting-started guide](https://developer.spotify.com/personal/documentation/soloist/tutorials/getting-started):

- There is an **ARM32 (`armv7l`) Linux build**, so the LS9's Cortex-A7 can run it.
- Linux audio goes through **PipeWire or PulseAudio**. ALSA or a pipe output is
  not documented.
- Builds **expire after 90 days** (exit code 10).
- An API key from a **Premium** account is required. The key belongs to that
  user.
- Spotify forbids redistributing the binaries.
- The minimum glibc is not stated. The 64-bit build is tested on glibc 2.41.

On the stock LS9 this does not fit yet. Its userland is glibc 2.27 with no
PulseAudio or PipeWire, and modern PipeWire expects syscalls newer than kernel
3.8 provides. A firmware also cannot bundle Soloist. A workable design is
librespot as the built-in, redistributable default, with Soloist as an
optional backend the user installs. The device would download the official
build with the user's own key, refresh it within 90 days, and run it with a
small PulseAudio or PipeWire sink feeding the firmware's mixer. That
realistically needs the kexec kernel and a newer glibc sysroot. Keeping the
stock LS9 keeps official Spotify Connect without either.

### Sendspin on the stock LS9

[Sendspin](https://www.sendspin-audio.com/) is Music Assistant's
synchronised streaming protocol. The question is whether a native player can
run next to the stock renderers. Checked on 2026-12-20:

| Item | Finding |
|---|---|
| Official armv7 build of `sendspin-cli` 1.0.1 | Does not run on the LS9. It needs glibc 2.38 and `GLIBCXX_3.4.32` and links Avahi, PortAudio, PulseAudio and PipeWire. The LS9 has glibc 2.27, LLVM `libc++` for the framework and kernel 3.8.13 |
| Custom build | Possible. `sendspin-cpp-cli` can be built ALSA-only (`SENDSPIN_CLI_WITH_PORTAUDIO/PULSE/PIPEWIRE=OFF`), mDNS is optional and `-s host` connects out without it. A fully static musl build avoids the library mismatch. Kernel 3.8 has no `getrandom`, so its crypto needs a `/dev/urandom` fallback |
| Hardware | Cortex-A7 with NEON, hard-float, about 117 MB free RAM, 32 MB `/tmp`, about 47 MB free on `/lsync` |
| Audio output | One PCM (`hw:0,0`, 48 kHz S32_LE stereo, one substream). `airplay_v2` opens ALSA directly and Spotify uses `AudioTrack`; the PCM is closed while idle |
| Output focus | The `libre.sourceswitch` Binder service ([Source handover](#source-handover)). A network client cannot request it (status 3) |
| Volume and partner | The controller sets the volume; the LS9's ALSA level is fixed. A Kleernet partner follows automatically because all audio passes through the controller's DSP |
| Start at boot | No unconditional boot hook on a writable partition (see below). Start it after each boot, or through Cast's process list when Cast is enabled |

**Test client for the focus service.** A static ARM program
([`tools/ssclient`](../tools/ssclient/README.md), about
240 KB, musl) was built from AOSP's Android 4.0 servicemanager `binder.c`
(Apache-2.0). It was patched to handle calls that arrive during its own call,
to send no reply for one-way calls, and to acknowledge reference counts. It
needs none of the LS9's libraries. On 2026-12-20 it ran from `/tmp` on the
chief A100:

| Time | What happened |
|---|---|
| 0 ms | `ssclient` calls `PlayMySource(listener, 31)`. `mediaserver` logs `isAllowed waiting for host` and sends `IsAllowedRequest` `31` to the controller |
| +50 ms | The controller answers `IsAllowed` `1` and logs `Switch to source:31`. The LS9 sends `Current Source` `31` |
| +56 ms | `PlayMySource` returns 1 (granted) |
| +1.1 s | The controller pushes `volume control` `29`. `mediaserver` passes it on as listener callback 3, `OnVolumeChangeEvent "29"` |
| 30 s | `DisconnectMySource` clears the focus. The LS9 sends `Current Source` `0` |
| 31 s | After the process exits, `mediaserver` logs `binderDied` |

A first attempt sent an Android interface token. `mediaserver` then read the
listener as `nil` and the source as `3014757` (the UTF-16 characters `e.`)
and granted nothing. Its log, tag `SourceSwitch-Native`, shows each step.

**Audio from our own program, live-confirmed.** With tinyalsa (AOSP 4.0, BSD)
added, the client opens `hw:0,0` itself once it holds the focus. Use the same
format as `airplay_v2`: S32_LE, 48 kHz, 2 channels, 1024-frame periods ×4.
The PCM is free whenever no renderer is active. The first run wrote 3 s of tone
without errors but was silent. **The controller keeps the amplifier muted until
the LS9 reports playback.** The client must call `UpdatePlayerState(listener,
0)` (transaction 4, 0 = playing) after the grant:

| Time | What happened |
|---|---|
| 0 ms | `PlayMySource(listener, 31)` granted as before |
| +90 ms | `UpdatePlayerState(0)`. The LS9 sends `Play Status` `0` to the controller |
| +0.6–0.9 s | The controller logs `DSPD amp mute:0`, ramps `DSP20E Volume` to 29 (−26.9 dB) and `D83 A100 unmute` |
| 1.7–5.6 s | 4 s of 440 Hz at −30 dBFS written to `hw:0,0`. **Heard on both speakers**: the Kleernet partner follows |
| 5.6 s | `UpdatePlayerState(1)`. The LS9 sends `Play Status` `1`, and the controller mutes the radio link |
| 17.6 s | `DisconnectMySource`. The LS9 sends `Current Source` `0` |

`mediaserver` itself only sends `IsAllowedRequest`, `Current Source` and
`AUDIO_OUTPUT_FS`. The renderers send `host App control` (`SPEAKER_ACTIVE`)
and other messages through `luci_service`'s own Binder service,
`luci_.transport` (`android.os.ILuciTransport`, with an interface token).
There, transaction 6 is `setPlayerState(int)` and transaction 8 is
`writeRemoteMessage(msgbox, length, text)`. The test did not need them.

**Callbacks, live-confirmed.** In a 120 s run the client held source 31 as
"playing" and mirrored every play-control event back with
`UpdatePlayerState`:

| Event | What happened |
|---|---|
| Touch Play/Pause | Controller key code 1, then `Play Control` `PAUSE` to the LS9. Our listener gets callback 2, `OnPlayControlEvent "PAUSE"`. The client sends state 2, the LS9 sends `Play Status` `2`, and the controller mutes the radio link |
| Touch Play/Pause again | `Play Control` `RESUME`, then `OnPlayControlEvent "RESUME"`. The client sends state 0, the LS9 sends `Play Status` `0`, and the controller unmutes the amplifier and radio link |
| AirPlay started from a phone | The LS9 sends `IsAllowedRequest` `1` and the controller answers `IsAllowed` `1`. Our listener gets callback 1 (stop) and answers `NotifyPlaybackStopped` (transaction 3). Then come `Current Source` `1` and `Airplay Control` `ALLOW`, `AVAILABLE` (`OPEN_AIRPLAY`). AirPlay plays normally |

So a client on source 31 behaves like a stock renderer: it gets the output,
unmutes the amplifiers, follows the touch keys and hands over cleanly. A
Sendspin player can use this client as its focus and output layer. It would add Sendspin's network
side and feed decoded PCM to `hw:0,0`.

### Starting a custom program at boot

Checked on build 3957 (2026-12-20), statically and on the chief A100. The
root filesystem (`mtdblock9`, squashfs) is read-only. Three partitions are
mounted read-write as yaffs2:

| Mount | MTD | Size | Contents | Links into it |
|---|---|---|---|---|
| `/factory_setting` | `mtdblock4` | 5 MB | Scripts expect a serial, client certificate and PlayReady store. The saved copy holds only two MAC address files | `/factory` |
| `/system/chrome` | `mtdblock10` ("app") | 125 MB, 53 MB free | Google Cast: `cast_cli`, `cast_shell`, `process_manager`, `process.json` | `/chrome` |
| `/lsync` | `mtdblock16` ("localstorage") | 49 MB, 47 MB free | Libre settings and data | `/data` → `/lsync/data1`, `/config`, `/marvell` |

`/tmp` (32 MB) and `/fw` (150 MB) are tmpfs.

**Nothing that starts unconditionally runs code from a writable partition.**
`init.rc` and the scripts it calls run from `/system/bin` and `/sbin`:
`mount_partition.sh`, `startup.sh` (all Libre daemons), `copy.sh`,
`check_bin.sh`, `init_modules.sh`, `run_amp.sh`, `boot_complete.sh` and
`unmute_audio.sh`. They only create directories and files on `/lsync` and
change their permissions.

**Conditional hook: Google Cast.** `castlucicomm` and `LibreManager` run
`start cast_receiver` when Cast is enabled. The service (`user chrome`) runs
`/sbin/cast_receiver.sh`, which runs `/chrome/cast_cli`. `cast_cli` starts the
services listed in `/chrome/process.json` through `process_manager`. All three
are on the writable Cast partition. On the test unit Cast was not running
(`init.svc.cast_receiver` unset), so this hook only works where Cast is set
up. A Cast software update can also rewrite `/chrome`. A second, edited copy
of `cast_receiver.sh` and `process.json` in `/lsync/data1` is kept up to date
by `LibreManager` (`sed -i`), but build 3957 never runs that script.

The first player will run manually from `/tmp`. For later persistence,
`/lsync` is mounted without `noexec`, but storage alone does not solve
startup or [application rollback](LS9_USERSPACE.md#deployment-and-failure-handling).

### Power actions on V44

Tested on 2026-12-20 on the chief A100 of a Kleernet pair (controller V44,
LS9 V3957, mains power) during AirPlay playback at volume 48. Network checks
ran every 3 s and the service USB log ran alongside.

| Time | Request | Controller log | Network side |
|---|---|---|---|
| 0 s | group 2 `0x4D`, value `0` (**Standby now**) | `ID:024d`, `D83 A100 mute` | Ports 50007 and 7777 open |
| +3 s | | `DSP20E Mute:1`, `DSPD amp mute:1`, `standby`, source LED off, power LED 6, `D83 A100 mute`, `D83 B100 mute` | Playback `state` 1 → 0, AirPlay paused |
| +3 s to +30 s | | | Both ports open, status reads answered |
| +30 s | group 2 `0x33`, empty (**Wake**) | `ID:0233`, `Wakeup from 1;`, `DSPD amp mute:0`, `DSP20E Mute:0`, `touch ext:1`, LEDs back on | |
| +31 s | | Volume ramp 0 → 48 (−15.94 dB), `D83 A100 unmute` | |
| +33 s | | | Playback `state` 0 → 1 |
| +35.5 s | | `LIBRE_BT_PLAY_PAUSE` | |

The listener confirmed both speakers went quiet at standby and resumed at
wake, matching the logs. This standby mutes the DSP, amplifier and Kleernet
partner and pauses the network stream. The LS9 keeps running, so the
speaker stays controllable over the network and wakes on `0x33`. The
`1` in `Wakeup from 1` is a caller-supplied reason code. The wake
routine checks the previous power state separately at `0x39F0A`.

**Retest: is there a power state on the network? (2026-12-23)** Same
chief A100, an AirPlay session from Music Assistant active. A recorder
followed the event port (7777), every port-50007 frame and the status and
playback JSON every 2 s, with the LS9's LUCI log alongside:

| Signal | At standby (group 2 `0x4D` 0) | At wake (group 2 `0x33`) |
|---|---|---|
| Status JSON `STBY` | Stays `1` (it is `1` while playing too) | Stays `1` |
| Status JSON `netstate` | Unchanged | Unchanged |
| Event port | `Play Status` `1` and `Current Source` `0` within 40 ms; no `NET_STANDBY_START`/`END` or `STANDBY_STATUS` | Nothing |
| Controller → LS9 (LUCI) | `Play Control` `STOP` (MID 40), then the LS9 sends `Play Status` and `Current Source` | The wake frame reaches the controller in a tunnel message (MID 112); no reply that marks a wake |
| Playback JSON | `state` 1 → 0 | Stays 0 |
| Observed | Both speakers off | First wake (30 s after standby): the speaker stayed off, as far as the listener could tell. Second wake, about 2.5 minutes later: on again |

So the network shows standby only as a stop that any normal stop also
produces, and shows nothing at wake. There is no reliable power state for
Home Assistant or Music Assistant without the controller's own log. Music
Assistant's AirPlay sender also kept "playing" after the standby stopped
the speaker's AirPlay renderer, with its progress running.

**Where V44 keeps the power state, and who can read it.** The state is the
power byte at RAM `0x20000151` (3 active, 4 standby; see
[A100_BOOT.md](A100_BOOT.md#shutdown-and-wake)). The firmware never sends it
over a path the LS9 or the network can see:

| Path | What V44 does |
|---|---|
| Port 50007 power action `0x024D` | Value 0 calls `0x3BC38`, value 1 the power-off key, value 2 restart. No reply |
| `0x3BC38` (Standby now) | Queues job `0x0C`, the LUCI `Play Control` `STOP` to the LS9, unless a flag at `+0x2E` is set or the source is Analog IN (`0x19`); then starts timer 9, which enters state 4 three seconds later without a message |
| Port 50007 wake `0x0233` | Calls the wake routine `0x39EE4(1)` and the touch-wake helper. No reply |
| Wake routine `0x39EE4` | Refreshes the activity time and clears the AUX standby flag. Resumes (dispatcher action 5) **only if the power byte is 4**, logging `Wakeup from %d` on the service USB. Otherwise does nothing. Sends nothing to the LS9 |
| Status JSON (`0x0237`) | `STBY` is saved setting `0x11`, not the power byte |
| ASCII console `cmd playstate` | Prints the byte before it, `0x20000150`, which the LS9 message handler sets from the play status. Read live: `get playstate:1 OK` |
| Other console words | None reads the power byte (no reference to it in the parser range) |
| Service shell `getvalue` (`powerflag`) and the debug log (`standby`, `Wakeup from`) | Only on the controller's USB service port |

So a remote client can send standby and wake but cannot read the result.
Two consequences: wake is harmless when the speaker is already on (the
routine ignores it outside state 4), and standby is harmless when it is
already in standby (timer 9 only acts in state 3). A wake that comes too
early, before the three-second standby transition finishes, is ignored.

**What each power action requests.** Atmel V44 dispatches the first
payload byte at `0x22E84`. The table separates observed behaviour from
static analysis. No power actions were sent to investigate these branches.

| Group 2 `0x4D` value | Controller path | Evidence |
|---|---|---|
| 0 | `0x3BC38` sends `STOP` if effective status is ASCII `0` and requested source is not 25. Job 12 at `0x2850C` uses the string at `0x29040`. Arms timer 9 and builds timer status `0x028E`. | `STOP` verified in V44 emulation with source 4. AirPlay paused on the live pair above |
| 1 | `0x3CEF4` builds `0x024E` with `{"poweroff":1}`, waits 500 ms and posts internal key `0x23`. Its handler enters power-off state 1, saves settings and requests LS9 shutdown. | Firmware only. Network wake can become unavailable |
| 2 | `0x3A3E4` builds the same reply and waits 500 ms. It follows shutdown with the power-on sequence. | [Restart observed over USB](#a100-restart-observed-over-usb). The saved log shows `close POWER` at +2.535 s and `Open POWER` at +3.282 s |

**Three different delays**

1. **Standby transition, 3 seconds.** The app's countdown expiry at
   `0x37186` and Standby now both call `0x3BC38`. The number 9 selects
   a [one-shot timer](#controller-timers-on-a100-v44). Its callback
   at `0x2F446` enters standby (state 4) only if the power state byte
   at `0x20000151` still holds 3 (active). Wake at `0x39EE4` selects
   the resume sequence, which restores state 3.
2. **Automatic power-off, 15 minutes on battery.** The check at
   `0x3B86C` runs in state 4 or with the AUX standby flag at
   `0x20000189` set. Battery readings 254 and 255 refresh the timestamp
   at `0x20003A18`. With a reading of 0–100, elapsed time above
   900,000 ms posts key `0x23`. The timestamp is shared with the
   inactivity check at `0x31D2E`. Activity can refresh it, so 15 minutes
   measures time since the last refresh. The key handler requests LUCI
   shutdown via `0x3C454` and switches off the power rails.
3. **Controller sleep, 10 seconds after power-off.** At `0x32B5C`
   the normal timeout requires state 1, battery state 0 or 1 and no
   active touch. `0x346AC` converts the touch sensor mask into the
   flag read by `0x3DBC0`. Otherwise the timer at `0x20003A1C` resets.
   The startup path at `0x35524` can separately request immediate sleep
   in state 1. The controller sets state 0 before sleeping. At `0x3CFD4`
   it clears [Arm's SLEEPDEEP bit](https://github.com/ARM-software/CMSIS_5/blob/develop/CMSIS/Core/Include/core_cm0plus.h#L395-L396)
   and executes `WFI`. The log text `Sleep...` describes the system
   power sequence without establishing a particular board current.

**STM32 cross-check.** With load address `0x08005000`, the equivalent
three-way branch is at `0x0801B110`. Timer 9 checks state 3 at
`0x08006766`. The battery timeout at `0x08010C00` tests the same
900,000 ms threshold and posts the same key. The sleep check at
`0x080119D4` also tests state 1 and 10,000 ms. Neither variant's
battery timeout has been verified on a live speaker.

## Next experiments

This is the research backlog. See [next steps](PROGRESS.md#next-steps)
for the current implementation priorities.

1. **Bass Boost below 125 Hz.** The in-room run found no change above
   125 Hz. The firmware explains it: without a B100 the A100 stays on the
   stereo program. A near-field or measurement-microphone run would only
   confirm that.
2. **UART capture.** The firmware puts the link on the controller's PB12 (TX)
   and PB13 (RX) at 115 200 baud and says the controller's CRCs are zero.
   Confirm both with a logic analyser on the board.
3. **Controller board.** Record the markings of the controller, DSP,
   amplifier, touch and LED chips and the Kleernet module, and look for an
   SWD header (the 10 KB bootloader is not in any update file). Trace the
   pins the firmware leaves open: the PA11, PA19 and PA03 supply enables,
   PA18, PB06, the PA23 wake input (the touch chip's interrupt line is the
   candidate) and the inputs PB00, PB01 and PB05.
4. **Power actions.** Done on 2026-12-20, see
   [Power actions on V44](#power-actions-on-v44). Still open: the same test
   on battery power, on Analog IN, and with the partner A100 as the target.
   On battery, check the predicted 15-minute power-off and subsequent
   10-second sleep delay separately. Record the last activity timestamp
   and whether a network wake still reaches the speaker.
5. **Next/previous in other sources.** Verified with injected keys on Spotify
   and URL streams. Try physical swipes with [watch-keys](PROTOCOL.md#watching-track-keys)
   during DLNA playback and compare a saved radio preset with a URL stream.
   AirPlay, Bluetooth and Cast still need playback tests.
6. **DSP20E channel test.** Compare a left-only and a right-only test signal
   at low volume before and after the L/R switch. Keep the Wi-Fi multi-room
   setting constant during this test.
7. **Group 3 app replies.** The B100 settings page used group 3 commands
   below `0x13`. The S100 firmware identifies six higher ones
   ([S100 partner settings](PROTOCOL.md#s100-partner-settings)). Confirm
   them with an S100 capture.
8. **Native Sendspin player.** Done as a first version in Rust:
   [`ls9-player sendspin`](../ls9-player/README.md#sendspin) advertises
   itself over mDNS, speaks the Noise-encrypted Sendspin 1.0.0-rc2 session
   with Music Assistant and plays its PCM stream on `hw:0,0` through the
   focus service (static musl build; `getrandom` falls back to
   `/dev/urandom` on kernel 3.8). Open: pairing, volume commands from the
   server, output delay calibration, start at boot.
9. **Open implementation.** Make a local speaker simulator from synthetic
   status, playback and volume fixtures. A first milestone is volume sync in
   both directions with the physical speaker disconnected.
10. **USB recovery.** Identify the carrier and module revisions, then verify
    the [A100 boot control and factory USB route](#a100-usb-boot-evidence)
    before considering an enumeration-only service test.
11. **Recovery first.** Before any on-device firmware trial, establish a
    documented recovery path and a restorable backup for that exact board.
    The network image alone cannot restore the complete speaker. The
    controller application is in hand from the update files, but its 10 KB
    bootloader is not.
