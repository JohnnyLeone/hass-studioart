# Replacement A100 controller: requirements

Controller replacement is deferred. The [current LS9 plan](LS9_USERSPACE.md)
keeps V44 in charge of the hardware. The emulator remains useful for
checking the controller side of the Linux interface.

This page collects what an open replacement for the A100's controller
firmware has to do to work with the stock LS9, the stock DSP programs, the
stock Kleernet radio and stock partner speakers. Each requirement links to
the research it rests on. "Must" marks behaviour the stock system depends
on. "Should" marks behaviour users or the app rely on. Progress is tracked
in [PROGRESS.md](PROGRESS.md).

Everything here is derived from the Atmel V44 image unless stated. The
STM32 controller variant follows the same logic at different addresses.

## Scope

- **Replace:** the controller application at flash `0x2800`.
- **Keep:** the LS9 Linux system (AirPlay 2, Cast, official Spotify
  Connect), the DSP programs, the radio firmware and the controller's
  bootloader at `0x0000`–`0x27FF`.
- **Do not ship** Revox code or data. The DSP programs, parameter images and
  radio firmware are extracted at install time from the owner's own update
  file, with hash checks, as the offline tools already do.

## Hardware target

| Item | Requirement | Source |
|---|---|---|
| MCU | Must run on the SAM D20-class part (very probably ATSAMD20J18: 256 KB flash, 32 KB RAM, Cortex-M0+) with an external crystal | [MCU family](HARDWARE.md#controller-firmware-image) |
| Memory map | Must link at `0x2800` with its vector table there. SP `0x20007FF0` in stock | [Boot](A100_BOOT.md#from-reset-to-the-main-loop) |
| Bootloader | Must leave `0x0000`–`0x27FF` untouched. Its update protocol is not known yet | [Firmware update](HARDWARE.md#controller-firmware-update) |
| Settings pages | Should keep the stock layout at `0x3E800` (settings) and `0x3F000` (presets), so a return to stock keeps the user's settings | [Settings](A100_SETTINGS.md#storage-map) |
| Variant check | Must refuse to run on the STM32 board variant | [Boot](A100_BOOT.md) |

## Interfaces

### LS9 link (must)

- SERCOM4 UART on PB12/PB13, 115,200 baud, 8N1, interrupt-driven receive
  ([link](HARDWARE.md#ls9-to-controller-link)).
- LUCI framing `AA AA [type] [id u16] 00 00 00 [len u16] [payload]` with
  zero status and CRC ([what the controller sends](HARDWARE.md#what-the-controller-sends-to-the-ls9)).
- Accept [LS9 replies](HARDWARE.md#traffic-observed-on-the-link) with a
  CRC and status 1. An empty type 2 `IsAllowed` completes the handover.
- On `UART_READY` (`0xAAAA`): send host version, device name request,
  `READ_netif`, version request, MACs and volume, in that order, then wait
  more than 2 s before audio setup ([handshake](A100_BOOT.md#ls9-handshake-and-audio-startup)).
- Handle every message ID in the [receive table](HARDWARE.md#what-the-controller-does-with-ls9-messages),
  in particular `0x40` volume (AirPlay and Cast volume), `0x0A`
  `IsAllowedRequest` with an immediate `IsAllowed 1`, `0x33` play status and
  `0x72` reboot request ([source handover](HARDWARE.md#source-handover)).
- Open the port 50007 tunnel (`Tunnel Start` `50007`) and answer `Tunnel
  Data` requests with the binary and ASCII protocol in
  [PROTOCOL.md](PROTOCOL.md#port-50007--control). This keeps the Studioart
  app and Home Assistant working.

### DSP (must)

- Bit-banged I²C on PA20 (SCL) and PB17 (SDA), 7-bit address `0x38`, 16-bit
  register addresses ([DSP chip](HARDWARE.md#a100-dsp-chip-and-programs)).
- Boot: the ADAU1761 register sequence, then program RAM from `0x0800` and
  parameter RAM from `0x0000`, twice with 100 ms between. Release amplifier
  mute only afterwards ([action 3](A100_BOOT.md#ls9-handshake-and-audio-startup)).
- Select DSP20E (stereo), DSP21E (2.1, B100 paired and Bass Boost on) or
  DSPTE (factory test) and use that program's
  [parameter map](HARDWARE.md#a100-dsp-chip-and-programs) for volume,
  loudness, tone, delay, input select, mono and mute.
- Delay 912 samples for local sources, 0 for radio audio (source 30).
- Poll parameter word 53 once a second for the Aux-In trigger and switch to
  Analog IN above 2048 ([Analog IN detection](HARDWARE.md#a100-dsp-chip-and-programs)).

### Panel (must)

- Bit-banged I²C on PA27/PA28: MBR3 touch controller `0x37`, LED driver
  `0x54` ([pin map](HARDWARE.md#controller-firmware-image)).
- Map touch sensors to the stock key codes, including swipes for next and
  previous ([touch keys](HARDWARE.md#controller-firmware-image)).

### Kleernet radio (must for partners)

- Bit-banged I²C with SCL on PB15 and SDA on PA12, 7-bit address `0x40`.
  Read reports when PA05 goes low. Reset and boot strap on PB08 and PA16.
- Registers `0xC1` pairing, `0xC2` unpair, `0xCA` role, `0xCD` band and
  `0xCE` RF power ([radio host interface](D83_RADIO.md#host-interface)).
- Partner messages on register `0x10` (type 1 B100, type 2 A100), including
  the mute and unmute messages that carry Loudness, volume and DSP mode
  ([partner messages](HARDWARE.md#controller-firmware-image),
  [B100 parser](HARDWARE.md#b100-firmware-v15)).
- Handle `?` reports `A1`–`A7`, including the `A3` pairing results
  ([reports](D83_RADIO.md#reports-to-the-a100)).
- Rebuild partner records from radio traffic after every start. They are not
  stored in controller flash ([pairing records](A100_SETTINGS.md#pairing-records)).

### Power and board (must)

- Rails and enables: PA01 + PB30 (switched in standby, load not
  identified), PA17 (probably radio), PA21 (LED driver), PA08 (amplifier),
  PB07 (speaker enable), PB16 (probably amplifier mute), PB14 (charger),
  with the stock [output order](A100_BOOT.md#output-order). Check the
  "probably" entries on the board.
- Battery ADC on PA10, adapter sense PB22 (EXTINT6), wake PA23 (EXTINT7),
  wired P100 sense PA09 ([pin map](HARDWARE.md#controller-firmware-image)).
- Standby, deep sleep and shutdown as in [power transitions](A100_BOOT.md#power-transitions)
  and [shutdown and wake](A100_BOOT.md#shutdown-and-wake).
- Watchdog serviced in every blocking wait.

### Service console (should)

- SERCOM5 UART on PA24/PA25, 115,200 baud. Keep a read-only status command
  for diagnostics. Do not expose destructive commands without a guard.

## Behaviour

| Area | Requirement | Source |
|---|---|---|
| Start-up | Reset-cause handling, panel check, settings load and repair, then the LS9 phase machine (states 20–23) | [Boot](A100_BOOT.md) |
| Timers | The 19 stock timer jobs or equivalents: tunnel retry, playback watchdog, standby, battery | [Timers](HARDWARE.md#controller-timers-on-a100-v44) |
| Volume | Same curve and dB values as stock, so partners and the app agree | [Volume](HARDWARE.md#a100-tone-and-bass-controls) |
| Bass Boost with B100 | Switch DSP program and B100 crossover code (14 ↔ 70) together | [DSP programs](HARDWARE.md#a100-dsp-chip-and-programs) |
| Partner sync | Send mute/unmute with Loudness and volume, follow the chief's volume on a secondary | [Partner messages](HARDWARE.md#controller-firmware-image) |
| Pairing | Start with `C1 01 04`, stop with `C1 00`, unpair with `C2`, set roles with `CA` | [Radio](D83_RADIO.md#what-the-a100-sends) |
| Settings | Delayed save (dirty flag 1 waits five seconds, 2 saves now), same defaults | [Settings](A100_SETTINGS.md) |

## Safety

- **Do not flash** a speaker until a recovery path is proven on an A100:
  SWD access to the controller, or a confirmed bootloader update path.
- Read and keep the bootloader and both flash pages before any write.
- Mute the amplifier before every DSP reload and release it afterwards.
- Never disable charging control or battery shutdown thresholds.

## Verification in the emulator

[`tools/a100_emu.py`](../tools/a100_emu.py) runs the stock Atmel V44 image
on a Cortex-M0+ model (Unicorn) with enough SAM D20 peripherals to boot. It
is the reference for differential testing: run stock and replacement images
in the same harness and compare the console, LUCI frames and I²C traffic.
It never contacts a speaker.

```sh
python3 -m venv /tmp/a100-emu && /tmp/a100-emu/bin/pip install unicorn
/tmp/a100-emu/bin/python tools/a100_emu.py --ms 9000
```

**What it models:** flash with the image at `0x2800`, RAM, the calibration
row, register files for SYSCTRL, GCLK, PM, NVMCTRL, PORT, SERCOM (D20
layout), TC and ADC with ready bits, SysTick and NVIC with write-1-to-set
enables, interrupts injected between execution slices, a decoder and
register-file devices on the three bit-banged I²C buses, and a minimal LS9
that answers a few requests and sends `UART_READY` and `netstatus`.

**What a stock boot shows (16 emulated seconds, about 2.5 minutes of wall
time):**

1. the V44 banner, LED and amplifier-mute set-up, factory defaults loaded
   from the erased settings page, battery and volume
2. touch controller initialisation on the panel bus (`TK Drv Init finished!`)
3. with reset cause "external", the synthesized power key, `LS9 dev Init`
   and `Open POWER...`
4. after `UART_READY`, the handshake frames in the documented order:
   host version `44`, device name, `READ_netif`, version, MACs, volume `20`
5. `LS9 Reboot OK`, `DSPD para init` and the ADAU1761 boot register writes,
   byte for byte as documented (`0x40EB` `7F`, `0x4000` `0F`, PLL
   `00 01 00 00 22 03`, …)
6. the full audio start-up: DSP20E downloaded twice, then tone, mono, L/R,
   loudness, volume, gain trim, mute, delay 912 and input select, matching
   the documented map (words 8, 140, 139, 142, 141, 136; 51/52 = 3.0 for
   Bluetooth; −34.95 dB at volume 20)
7. amplifier mute released, `READY_FINISH`, then `WLS drv Open` 1.2 s
   later, the same gap as the real capture
8. the radio band write `CD 06` and the default source, Bluetooth
   (`OPEN_BT`), followed by a settings save

**Found with the emulator:** the SAM D20 identification, the radio bus
clock and data roles (PB15 SCL, PA12 SDA), and that the stock firmware
reads the factory calibration row and waits for the external crystal.

**Modelling notes.** Injected interrupts must save the condition flags
(xPSR). Without them a SysTick between a compare and its branch sends the
I²C delay loop round 2³² times. UART bytes must arrive at least a dozen
per millisecond or the start-up handshake repeats. The DSP uses 16-bit
register addresses, and its level readback returns 0 so the Aux-In trigger
stays quiet. PA09 (P100 sense) is held low.

### Radio report replay

Run the controller against a scripted chief and one synthetic A100 partner.

```sh
/tmp/a100-emu/bin/python tools/a100_emu.py --radio-demo
```

The demo runs for 11,000 emulated milliseconds by default. It sets
PM.RCAUSE to system reset (`0x40`). The original boot scenario uses
external reset (`0x10`). In an offline run with that cause, the first
nonzero A2 version report triggered [factory recovery](A100_BOOT.md#recovery-paths).
The controller sent `C2` and attempted a D83 update. The emulator has no
connection to physical flash or a speaker.

The FIFO pulls PA05 low. Stock code selects register `0x3E` and reads
one length-prefixed report per poll. The [seven inputs](D83_RADIO.md#reports-to-the-a100)
cover CU role, version 3, pairing start and success at position 4, link
up, presence mask `08` and a partner announcement. The controller itself
builds the partner record and sends info, DSP, control and mute messages.
It prints `Demo partner` with ID `SIM000001` in the paired-device JSON.

The optional `test_local_controller_radio` in
[test_a100_emu.py](../tests/test_a100_emu.py) requires Unicorn and the
private Atmel V44 image. It also queues `3F A7 00 00` and advances the
same board another second. Both the presence and information-valid flags
clear in RAM. The FIFO retries a short read in full, a modelling choice
that still needs verification on hardware. The test exercises controller
behavior with supplied inputs. It does not execute the 8051 firmware or
simulate the wireless exchange.

### Playback and standby replay

Run one continuous session with the private V44 image and Unicorn.

```sh
/tmp/a100-emu/bin/python tools/a100_emu.py --playback-demo
```

The demo boots with system reset and requests network source 4. The LS9
model waits for V44's `IsAllowed 1`, acknowledges it, then sends current
source, play status and one position per second. It models selected
[SET acknowledgements and GET replies](HARDWARE.md#traffic-observed-on-the-link).
The firmware reads the MBR3 sensor mask at I²C address `0x37`, register
`0xAA`. Each gesture holds each mask for 80 ms, then releases all sensors.
The emulator never injects key codes or writes controller state.

| Input | Stock V44 response checked by `test_local_controller_playback` |
|---|---|
| Source 4 request | One `IsAllowed 1`, transition from Bluetooth to active network playback |
| Tap `04`, then `10` | Volume 20 → 22 → 20 and matching LUCI volume messages |
| Tap `01` twice, 2.6 s apart | `PAUSE`, then `RESUME` after the [position timeout](HARDWARE.md#controller-timers-on-a100-v44) |
| Swipe `02 01 08`, then `08 01 02` | `NEXT`, then `PREV` |
| Tunnel group 2 `4D 00` | `STOP`. State 3 at 2.8 s, DSP and amplifier muted and state 4 at 4.1 s |
| Tunnel group 2 `33` | Wake reason 1, unmute, `RESUME`, state 3 and active playback at volume 20 |

The mock reports ASCII `2` and stops position updates on either `STOP`
or `PAUSE`. It resets the position on track changes. The test verifies
the controller's commands and state transitions. It does not run Spotify,
decode audio or establish how a real renderer handles `STOP`.

### Wake ordering with the temporary LS9 player

`test_local_controller_wake_order` boots the private V44 image, sends
Standby now and waits five seconds. The mock LS9 requests source 31.
There is no panel input. The offsets below are relative to that request.

| Wake input | V44 console | LUCI Play Control sent by V44 |
|---|---|---|
| −1,250 ms (additional replay) | Wakeup from 1 | RESUME at −948 ms |
| −60 ms | Wakeup from 1 | RESUME at +242 ms |
| +150 ms | Wakeup from 4 | PAUSE at +612 ms |

This reproduces a Pause without a user gesture. The mock reports the
requested source, but the selected-source byte at `0x20001355` stayed
at 19 in these runs. The timings are model observations. On hardware
even a Wake received just before stream start can overlap the output
claim. Do not discard Pause callbacks based on timing alone.

### Automatic radio and lost acknowledgements

Run the failure and recovery scenario with the same private image.

```sh
/tmp/a100-emu/bin/python tools/a100_emu.py --retry-demo
```

The demo starts with a secondary and no partner. `AutomaticRadio` watches
PA16 and PB08, announces the selected role and version when both go high,
and responds to controller writes on I²C. It handles role selection
(`CA`, applied on reset), version query (`C5`), pairing start and stop
(`C1`) and link removal (`C2`). The earlier `--radio-demo` still uses a
preloaded FIFO. Both run with system reset.

| Input | Stock V44 response |
|---|---|
| Empty group 3 `01` on a secondary | Sends `CA 00 1E`, reopens the radio as chief and sends `C1 01 04` after the [controller delay](D83_RADIO.md#pairing-from-the-app) |
| No partner during the active window | Reads `3F A3 01 04`, logs `D83_pair_stop` and returns to idle without sending `C1 00` |
| Drop six `IsAllowed` ACKs on source 4 | Sends `IsAllowed 1` six times including the original. Still reports playback when the renderer pushes continue |
| Drop just the first ACK on source 1 | Sends twice. The second ACK cancels [timer 6](HARDWARE.md#controller-timers-on-a100-v44) |
| Repeat group 3 `01` with a partner present | Sends another `C1 01 04`, consumes success and link reports and builds the `SIM000001` record |

The radio clock is a **simulation assumption**. `AutomaticRadio(tick_ms=1)`
uses one emulated millisecond per radio tick, making the 60 × 100 tick
window six seconds. A synthetic A100 at position 4 responds on the next
100-tick chief retry. The model omits RF traffic, flash writes and the
hardware delay after a radio ACK. The timeout and manual stop use the
same A3 result. The tests distinguish them by the controller writes.

`board.ls9.drop_acks(0x0B, 6)` suppresses only that many empty SET replies
and records their board ticks in `board.ls9.dropped`. The LS9 still
processes the request. Current Source, Play Status and Current Time
arrive independently. An active playback report alone cannot establish
that the acknowledgement reached V44.

### Link loss and recovery

Run the app restart and reconnection scenario with the private Atmel
V44 image and Unicorn. All commands stay within the emulator.

```sh
/tmp/a100-emu/bin/python tools/a100_emu.py --recovery-demo
```

In this 31.7-second session V44 pairs once with a synthetic position 4
A100. The demo prints the controller's A4 link status, presence mask and
two partner flags alongside the radio model's retained pairing.

| Stage | Expected result |
|---|---|
| 300 ms outage | A4 reports loss and recovery. Mask `08` and both partner flags survive. |
| 1,400 ms outage | The simulated presence counter expires. V44 clears both flags and sends `"paired":[]`. |
| Partner returns, first info reply withheld | V44 sees the partner before it has valid information. Its [three-second retry](D83_RADIO.md#link-loss-and-recovery-on-the-chief) restores the ID and name. |
| App restart via group 2 `4D 02` | V44 closes the radio and clears the partner record. A second LS9 startup handshake runs. The radio reopens and the same partner returns without another `C1` write. |

`AutomaticRadio.partner` controls reachability. Pairing survives a reset
of the same model instance, and `C2` forgets it even during an outage.
The model uses a boolean for the A100 association and an optional B100
with a fixed ID. It does not persist a D83 flash journal across emulator runs.
At the default assumed clock the mask expires after 500 ms. A returning
peer is reachable immediately. Both are model choices.

### Dual partner replay

Run V44 as chief with two previously paired partners. The demo sends
group 3 commands through the emulated LS9 and polls paired status after
each step.

```sh
/tmp/a100-emu/bin/python tools/a100_emu.py --dual-demo
```

| Action | A7 mask | Partners in V44 reply `04` | B100 raw crossover | Full DSP download |
|---|---|---|---|---|
| Boot with Bass Boost off | `09` | A100, B100 | 14 | DSP20E |
| Enable Bass Boost (`12`) | `09` | A100, B100 | 70 | DSP21E |
| Set crossover (`0B`) | `09` | A100, B100 | 42 | None |
| A100 disappears | `01` | B100 | 70 | None |
| A100 returns | `09` | A100, B100 | 70 | None |
| B100 disappears | `08` | A100 | Absent | DSP20E |
| B100 returns | `09` | A100, B100 | 70 | DSP21E |
| Disable Bass Boost | `09` | A100, B100 | 14 | DSP20E |

The private-image test compares the I²C program and parameter writes
byte for byte with the [V44 images](HARDWARE.md#a100-dsp-chip-and-programs).
The chief resumes DSP21E without another boost or pairing command.
Even the loss of the other A100 can [reset a custom crossover](HARDWARE.md#paired-b100-controls)
as the chief asks the still-connected B100 for its settings again.

Only the chief runs stock code. The simulated radio gives positions 4
and 1 independent expiry timers and reports their combined presence.
It assumes the sub sets bit 0 of the second A7 mask, which V44 ignores.
The synthetic [V15 peer](HARDWARE.md#b100-firmware-v15) announces itself
on link up, answers info requests and addressed crossover, phase and
gain writes, and accepts A100 sync frames. It does not run the sub's DSP
or model its flash, mute or pairing procedure.

### Delayed B100 replies after restart

Run the same two-partner setup through a group 2 `4D 02` app restart.
Before restarting, the demo enables Bass Boost and sets a custom raw
crossover of 42. The sub has phase code 37 and gain −2 dB (radio byte
`82`, app value 4).

```sh
/tmp/a100-emu/bin/python tools/a100_emu.py --dual-restart-demo
```

The demo sets `B100.delay_ms` to 5,200 at restart. This is a deliberate
stress test. Each link announcement, reply and short acknowledgement
captures its bytes when sent and enters the radio's read queue after
the delay. The A100 partner and D83 status reports remain immediate.
Link loss, radio reset and unpairing discard undelivered B100 replies.

V44 clears both partner IDs and starts the LS9 handshake again. The
radio retains both associations and reports mask `09`. The A100 ID
returns first. The chief selects DSP21E and [retries B100 info](D83_RADIO.md#delayed-subwoofer-information)
while group 3 still shows a [placeholder](PROTOCOL.md#paired-b100-settings).
Both IDs return without pairing or unpairing. Settings can still change
after both info flags are set.

| Checkpoint at the default CPU budget | A100 / B100 info | Sub crossover | Phase | Gain |
|---|---|---|---|---|
| Before restart | 1 / 1 | 42 | 37 | −2 dB |
| Radio closed | 0 / 0 | 42 | 37 | −2 dB |
| Waiting for B100 info | 1 / 0 | 0 | 0 | 0 dB |
| Both identities restored | 1 / 1 | 70 | 37 | −2 dB |
| Late retry and sync complete | 1 / 1 | 70 | 0 | 0 dB |

The first periodic sync sent zeros **before** the retry, so the retry
captured zero settings. Earlier replies still carried the original
values. V44 applied those first, replacing 42 with the boost preset
of 70. By the time the retry reply arrived, its values were stale.
V44 accepted it and synced `46 00 00` back to the sub. In a separate
trace at 14,500 instructions per millisecond, the retry preceded the
zero sync and phase and gain survived. This experiment does not measure
RF latency or establish what a physical B100 would retain in flash.

### Remaining limitations

The emulator still lacks LS9 error and special-case replies, ADC channels
other than a fixed battery reading, the RTC and EIC interrupts, deep sleep,
the real speed of the bit-banged buses (the DSP download takes about 0.5 s
here against 0.76 s on the speaker) and cycle-accurate timing (48,000
instructions per emulated millisecond).

The LS9 model sends `netstatus` once and never answers later polls, so
V44's 60-second recovery timer would reset it in a longer run. It also
ignores a PB07 reset pulse on its own, because it follows the `close POWER`
and `Open POWER` console lines.

## Open before implementation

1. A proven recovery path (SWD pads or bootloader protocol). This is the
   critical path.
2. Board check: chip marking, pin continuity, I²C devices.
3. Check reconstructed LS9 reply bytes against a UART trace, including
   special handlers and errors.
4. Unidentified radio registers and the radio's timer units
   ([D83 open items](D83_RADIO.md#what-is-not-established)).
