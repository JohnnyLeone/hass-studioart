# D83 Kleernet radio firmware

The A100's Kleernet module ("D83") runs **8051 code from a DARR83 SDK**.
Both A100 V44 host updates carry the same 100,272-byte radio update. It holds
a bootloader and two application images, one for each radio role. This page
reconstructs their layout, the pairing exchange between two radios and what
the A100 controller sees of it. Storage records are in
[A100 persistent settings](A100_SETTINGS.md#d83-nonvolatile-storage).

The radio trace is static. The [controller emulator](CONTROLLER_REQUIREMENTS.md#radio-report-replay)
also runs V44 against synthetic reports. No radio was read, written or
reflashed. Code addresses are 8051 addresses. Each application maps at
`0x2000`, the bootloader at `0xA000`. XDATA addresses are marked as such.

```sh
python3 tools/d83_image.py fw/host-images/A100_ATMEL_host.bin
```

The [offline tool](../tools/d83_image.py) checks the host image hash, splits
the update, lists each log string with the code that loads its address and
decodes both command switches into the register table below.

## Layout

| Part | Update range, inclusive | Loaded bytes | Identification |
|---|---|---|---|
| Bootloader | `0x0100–0x0C57` | 2,904 | `DARR83_CU-MU_BOOTLOADER_7674_01.00.22` |
| MU application (secondary) | `0x3100–0xA55C` | 29,789 | `Revox WA400&200 V1.01.16_MU` |
| CU application (chief) | `0x10100–0x187AB` | 34,476 | `Revox WA400&200 V1.01.16_CU` |

The three headers at `0x10`, `0x3000` and `0x10000` give the initial byte
count at +1, source within the 64 KiB bank at +5, destination at +7 and
entry at +9, all little-endian 16-bit. Header and padding bytes are excluded.
The bootloader starts at `0xA04D`. Its scan at `0xA490` and read at
`0xA554` use the shared journal pointer at `0xAB54`. At `0xA624–0xA662`
record byte 1 equal to `0xAB` selects the CU header. Other values select MU.
The loader checks the header at `0xA69B`, transfers in 2 KiB chunks at
`0xA96F` and passes control through `0xA225`.

The initial MU and CU loads cover `0x1348` and `0x124B` bytes. Each
application carries duplicate six-byte descriptors at `0x2020` and
`0x2026`. The first two words delimit the remaining load, respectively
`0x3348–0x945C` and `0x324B–0xA6AB`. MU `0x26C7` reads the descriptors
and `0x27C6–0x27E9` computes end minus start plus one. The continuation
starts with a jump to the receive handler in each build. The main loops
call it via MU `0x78EF` and CU `0x8B7C`.

Both applications start with `LJMP 0x2149` at `0x2000` and report
`DARR83_SDK_Version_0.48l` and a build of **16 April 2019** (MU 10:05:35,
CU 10:04:52). The version strings name Revox's WA400 and WA200 wireless products, so the A100
reuses that radio firmware. Mapping both images at `0x2000` is confirmed by
their storage pointer table: `MOV DPTR, #0x9124` at MU `0x36F3` points at the
little-endian constant `0x01F000` that follows the log strings.

The code is compiled C with a software stack (frame helpers at `0x30FA` and
`0x3160`) and heavy fragment sharing, so Ghidra finds few function
boundaries. Log strings go to a print routine at `0x2BC9` (CU `0x2BC8`) with
the address split over R2 (low) and R3 (high). That is how the tool finds
their callers.

## Code map (MU)

| Code | Log string | Role |
|---|---|---|
| `0x36D3`–`0x37F1` | `ACSE=`, `CELL_ID=`, SDK and build strings | Start-up banner |
| `0x3A0E`, `0x3A3C` | `MU send repeat ACK`, `Pair NG` | Pairing retry and timeout |
| `0x3CDC`, `0x3CF4` | `coco set to default`, `coco force to default` | Link identifier reset |
| `0x3D65` | `speaker type set to` | Shared record, type nibble |
| `0x3DA6`, `0x3DCE` | `CMD SET CU`, `CMD SET MU` | Role change, writes the shared record (`0x9124`) |
| `0x3E19` | `got RF power set cmd` | RF power |
| `0x3E49`–`0x3F0D` | `MU rev CMD_MSG_TYPE_UNIQUE_KEY` … `Pairing success` | Pairing exchange |
| `0x3FD3`, `0x402F` | `Pair Start`, `Pair Stop` | Pairing window |
| `0x40AE`–`0x414D` | `Disable`, `Enable`, `Enter standby`, `Exit Standby` | Radio power |
| `0x418B`–`0x43A9` | `Total blk=`, `Next blk=`, `Load data`, `Use default`, `Blk erase`, `Wrt` | Slot journal (see storage) |
| `0x4491`, `0x45DF` | `COCO=`, `Set MUAD=` | Link identifier and MU address |
| `0x46B2`, `0x47F6` | `I2Cslv_Reinit`, `Init I2C_Slv_Init` | Host I²C slave |

The CU has the same structure plus a band table. It logs combinations such
as `2.4G + 5.2G + 5.8G is set` and single channels `2.4G CH1` to `5.8G CH3`
(`0x3FB1`–`0x4050`). Those match the A100's band register `0xCD` values
4, 5 and 6 (2.4, 5.2 and 5.8 GHz) in
[the Kleernet radio interface](HARDWARE.md#controller-firmware-image).

## Pairing exchange

Each radio keeps a pairing state in XDATA `0x06F3`. Radio-to-radio control
messages are staged at XDATA `0x0580` as `0x10` followed by a type byte.

| Type | Direction | Content | Sender |
|---|---|---|---|
| `0x10 0xD3` | CU → MU | Three identifier bytes from XDATA `0x1335` followed by position | CU `0x3AE3–0x3B2A` |
| `0x10 0xD4` | MU → CU | ACK | MU `0x3F49` |
| `0x10 0xD5` | CU → MU | `PAIR_FINISH` | CU `0x449B` |

```
CU                                  MU
Pair Start                          Pair Start
state 2: send UNIQUE_KEY  ───────▶  state 2: take key as link identifier,
                                             store position (XDATA 0x073D)
                          ◀───────  send ACK, state 3
state 2: on ACK                     state 3: resend ACK every 150 ticks
send PAIR_FINISH          ───────▶  on PAIR_FINISH: program identifier
wait 500 delay units, save ID               (XDATA 0xFC75–0xFC77), state 0
"Pairing success", Pair Stop        "Pairing success", Pair Stop
report ? A3 02                      report ? A3 02 <position>
```

On the MU:

- **Key.** `0x3E49`–`0x3E8E` combine the received bytes into the three-byte
  link identifier ("COCO"), kept at XDATA `0x1326`. The previous identifier
  is backed up at XDATA `0x1322`.
- **Position.** The fifth byte of the received record becomes the position
  (`pair sucess with position=`). Zero is logged separately.
- **Timeout.** When the window counter at XDATA `0x06DB` runs out in state 2 or 3,
  `0x3A1B`–`0x3A49` restore the backed-up identifier, return to state 0, set
  bit 6 of XDATA `0xFC1C`, stop pairing, log `Pair NG` and report failure.
- **Window.** `Pair Start` (`0x3FC8`) sets bit 3 in the flags at XDATA
  `0x131D` and loads 120 into the window counter. A role byte at XDATA
  `0x1337` decides whether the radio starts in state 1. `Pair Stop`
  (`0x4024`) clears the flag again.

The CU acts on the ACK at `0x448C` only in state 2. It sends `PAIR_FINISH`,
waits 500 delay units (`0x3781` with `0x01F4`), programs its identifier from XDATA
`0x1335` (`0x49B3`, `0x4973`), logs `Pairing success`, stops pairing and
reports success.

### State transitions and persistence

The window and retry counters run at **different rates**. The window
decrements once per 100 calls to the timer routine. The retry counter
decrements on each call. The base period remains unmeasured.

| Transition | MU | CU |
|---|---|---|
| Start → 1 | `0x3FC8` requires role 1 for state 1 | `0x453F` requires role 0 for state 1 |
| 1 → 2 | `0x39D9` loads retry 150 | `0x3A6C` loads the saved ID and sets retry 100 |
| In 2 | Accept D3 only in this state, stage ID and position, send D4 and enter 3 | At retry zero, reload 100 and send D3. D4 triggers D5, save and exit to 0 |
| In 3 | Resend D4 when retry expires. D5 saves the staged ID and exits to 0 | No corresponding wait for confirmation |
| Expired window | Restore previous ID and report stop | `0x3B33` saves and applies the current working ID even on failure, then reports stop |

Both start routines snapshot the flags on first entry, set bit 3 and
load 120 into the window. **State 1 replaces that value with 60** at
MU `0x39EC` and CU `0x3A88`, giving roughly 6,000 base ticks after that
transition. MU sends the first ACK immediately, without restarting its
already running retry timer. Later retries reload 150 at `0x39FA`.
Manual stop and timeout share report code 1 but take different save paths.

MU `0x3EC4` saves the position **before** sending the first ACK.
`0x351E → 0x37FB` first writes the existing link record, then the
shared configuration. The new ID remains staged until D5. Thus a failed
pairing can still change the saved position. Flash contents after a
power loss have not been measured.

## Reports to the A100

The radio builds reports for the controller in XDATA `0x06FF` (MU) or
`0x0701` (CU) as
`FF <length> 3F <code> <payload>` and passes that buffer to the sender.
The A100 sees them as the [`?` status reports](HARDWARE.md#controller-firmware-image).

| Report | Payload | Built at | Meaning |
|---|---|---|---|
| `? A1` | `01` MU, `02` CU | MU `0x3592`, CU `0x34ED` | Role |
| `? A2` | `03` | MU `0x3F59`, CU `0x44E9` | Radio version, length 3 |
| `? A3` | `02`, position | MU `0x3F1A`, CU `0x44DE` | Pairing succeeded |
| `? A3` | `01`, position | MU `0x3A43`, `0x3CC9` | Pairing failed (`Pair NG`) or stopped by `C1 00` |
| `? A3` | `03`, position | MU `0x3CD4` | Pairing started by `C1` with non-zero data |
| `? A4` | `02` up, `01` lost, then position | MU `0x3A77` / `0x3470`, CU `0x3B92` / `0x33ED` | Link status, separate from pairing |
| `? A7` | Presence mask, speaker type mask | CU `0x3444` | Sent when either mask changes |

The A100 samples PA05 at `0x34080` after more than 50 ms between polls.
On low, `0x34790` selects register `0x3E`, issues a repeated START and
reads the length and exactly that many bytes. The leading `FF` stays
internal. `0x340DA` dispatches the status byte. `0x38C1C` handles A3 and
`0x374B8` handles A4. CU success at `0x44DE` sets the code without
refreshing the final position byte. V44 only consumes that byte on
success in MU role.

Linked MUs send `15 16`, position, a status byte and speaker type
(`0x348A`). CU `0x3BB9` maps positions 1–8 to presence bits 0–7. The
speaker type at XDATA `0x0684` controls the corresponding bit in the
second mask (`0x3D6F`). Each position refreshes a counter at
`0x0746–0x074D` to 6. The divided timer clears both bits when the
counter decrements to 1 (`0x393A`, `0x397A`). A100 uses only the first
mask, testing bit 0 for a sub and bits 2–3 for an A100.

### Link loss and recovery on the chief

The [V44 recovery demo](CONTROLLER_REQUIREMENTS.md#link-loss-and-recovery)
separates three signals on the A100 chief.

| Report | Atmel V44 response |
|---|---|
| `3F A4 01 04` | `0x374B8` stores link status 1 at `0x20001BC3` and position 4 at `0x20001BC6`. The partner stays present while the mask is still `08`. |
| `3F A7 00 00` | `0x340F2` stores mask zero at `0x20001BC5`. On the change, `0x2B3E2` clears the [presence and info flags](A100_SETTINGS.md#pairing-records). Group 3 `04` reports an empty list. |
| `3F A4 02 04`, then `3F A7 08 00` | A4 restores link status 2. The changed mask sets presence, records the tick at `0x2000393C` and sends the A100 information block at `0x2B374`. |

With the information flag still clear, V44 tests for **more than 3,000 ms**
at `0x2B392` and calls `0x301B0(1)` again at `0x2B428`. Both writes start
with `10 1C 0F 02 01`. The synthetic peer answers the second exchange
with `0F 02 01`, its nine-byte ID, 15-byte name field and position. V44
copies the identity, sets the information flag at `0x2AAD2` and sends
DSP, control and mute state. A new A3 pairing success is unnecessary.

The simulated radio sends A4 immediately when the peer disappears. It
assumes a freshly refreshed presence counter, so five divided ticks pass
before the empty A7. The actual counter phase and RF detection delay are
unknown. The three-second retry is measured in controller milliseconds.

### Delayed subwoofer information

The chief shares one retry timer at `0x2000393C` across both partners.
After more than 3,000 ms (`0x2B392`), V44 checks the A100 first and
then the B100, even when it just retried the A100 (`0x2B42C`). If the
sub's [record](A100_SETTINGS.md#pairing-records) has presence set and
information clear, `0x2B3D4` calls `0x31DD0(1)` to send `10 03 0F 01 01`.

The periodic sync uses a separate timer. Every time more than 500 ms
has elapsed (`0x356E8`), V44 checks for a volume change and either
partner's presence (`0x3570E`). With steady volume and a partner
present, every fourth check calls `0x39CA8` from `0x3578C`. It copies
bytes `1F–21` of the sub record into `10 07 0F 10 01 00` followed by
crossover, phase and signed-magnitude gain. There is no B100 info check
on this path. The V15 handler at `0x080069E6–0x08006A08` compares
these fields individually and applies changes.

In the [restart replay](CONTROLLER_REQUIREMENTS.md#delayed-b100-replies-after-restart),
this produced a sync with three zeros before the first full B100 report.
A replacement chief should wait for valid subwoofer information before
sending these settings.

## Host interface

The radio is an I²C slave at 7-bit address `0x40`. Its interrupt routine at
MU `0x46F8` reads the slave data register at XDATA `0xFF13`:

- a byte whose low six bits are `0x20` or higher selects a register for the
  next read (kept at XDATA `0x1012`). Reads go through the switch at
  `0x3B4F`, and `0x3E` is handled specially at `0x472B`
- every other byte is appended to the current message in a ring of 31
  slots of 36 bytes at XDATA `0x0757` (write index `0x100F`, read index
  `0x1014`). The main loop (`0x4828`) copies one message out and passes
  it to `0x48A6`

`0x48A6` sorts messages by their first byte, which is the register number
the controller writes:

- **bit 7 clear**, for example the controller's `0x10` partner messages:
  copied to the transmit staging area at XDATA `0x0580` and sent to the
  partner radio
- **`0xD6`–`0xDD`**: a direct switch at `0x49AD`
- **any other `0xC0`–`0xFF` byte**: the command switch at MU `0x3C33`,
  CU `0x4080`

The command switches test the low six bits through chained `DEC A` and
`ADD A, #−n` steps. That is why none of the register numbers appears as an
immediate. The same switch also handles the radio-to-radio pairing
messages.

| Byte | MU | CU | Meaning |
|---|---|---|---|
| `0xC1` | `0x3CB8` | `0x40D0` | First byte nonzero starts pairing and reports `? A3 03`. Zero stops and reports `? A3 01`. CU saves the second byte at XDATA `0x073F` |
| `0xC2` | `0x3CDC` | `0x40FF` | Reset the link identifier to its default (`coco set to default`): unpair |
| `0xC3` | `0x3D36` | — | Set position at XDATA `0x073D`, apply and save via `0x351E` |
| `0xC5` | `0x3D4A` | `0x414C` | Build version report `? A2 03` |
| `0xC7` | — | `0x4152` | Select 2.4, 5.2 or 5.8 GHz with 1, 2 or 3. No shared journal write seen here |
| `0xC8` | `0x3D50` | `0x4197` | Speaker type (`speaker type set to`), type nibble of the shared record |
| `0xCA` | `0x3D74` | `0x41B9` | Data 0 selects CU (shared record byte 1 = `0xAB`), otherwise MU (`0x12`). Both handlers hardcode record byte 2 to `0x1E` |
| `0xCB` | `0x3E07` | — | Stores a byte at XDATA `0x0740` |
| `0xCC` | `0x3CF4` | `0x4118` | `coco force to default` |
| `0xCD` | — | `0x424A` | Frequency band, CU only (`2.4G + 5.2G + 5.8G is set` and so on) |
| `0xCE` | `0x3E19` | `0x4428` | RF power (`got RF power set cmd`) |
| `0xCF`–`0xD1` | `0x3E20`, `0x3E2A` | `0x446B`, `0x4477` | Not identified |
| `0xD3` | `0x3E3E` | — | `UNIQUE_KEY` from the CU |
| `0xD4` | — | `0x448C` | ACK from the MU (`CU rev CMD_MSG_TYPE_KEY_ACK`) |
| `0xD5` | `0x3EE7` | — | `PAIR_FINISH` from the CU |

So the A100's documented registers line up: `0xC1` pairing, `0xC2` unpair,
`0xCA` role, `0xCD` band and `0xCE` RF power. The radio-to-radio messages
`10 D3`, `10 D4` and `10 D5` reach the same switch with the type byte first.

## What the A100 sends

| Controller routine | Write | Effect |
|---|---|---|
| `0x3947C` | `C1 01 04` | Start pairing. Logs `WLS drv start pairing...`, sets the pairing state (offset 9 of its status block) to 2 |
| `0x3CDC4` | `C1 00` | Stop pairing, state 0 |
| `0x38AC4` | `C2` (one byte) | Reset the radio's link identifier. Used on the `remove link` path |
| `0x39810` | `CA 01 1E` | Make the radio an MU. Then waits 800 ms and calls `0x39414` |
| `0x39874` | `CA 00 1E` | Make the radio a CU. Then waits 800 ms and calls `0x39414` |

The pairing toggle at `0x39D08` tests the A1 role byte at `0x20001BC0`
via `0x3D6A0`. In states 0 and 3 a non-MU requests MU role. An MU with
A3 success or A4 link up takes the remove path (`0x3C8E4`), otherwise
it starts pairing. State 1 cancels the pending change, state 2 stops
pairing. The second entry at `0x3A43C` can force the idle path. It requests
CU role for an MU and starts pairing for a CU. Callers include the binary
handler (`0x22CDE`) and `0x2ED08`.

### Pairing from the app

The empty group 3 `0x01` request calls `0x3A43C` with argument 1 at
`0x22CDC`. It clears the controller's pairing state at `0x20001BC9`
before testing the role. A chief writes `C1 01 04` even if already pairing.
In an offline V44 probe, three consecutive requests produced three starts
and no `C1 00`. The app command cannot be used as a stop toggle.

A secondary writes `CA 00 1E`, reopens the driver and enters state 1.
The controller calls `0x3B0A4` at `0x34068`, before its 50 ms poll check.
Outside state 1 it refreshes the timestamp at `0x20003940` and clears
the latch at `0x20003944`. In state 1, elapsed time **over 5,000 ms**
sets the latch and calls `0x3947C` once. The wait includes the blocking
role change. This is a controller delay before pairing starts, separate
from the radio's [active window](#state-transitions-and-persistence).

V44 stores the A3 result at `0x20001BC2`. Start (3) sets the controller
pairing state to 2. Stop (1) and success (2) both return it to 0.
Only success triggers the partner information write at `0x38C4C`.
The [retry demo](CONTROLLER_REQUIREMENTS.md#automatic-radio-and-lost-acknowledgements)
exercises both outcomes through the normal I²C read path.

**Positions.** In `C1 01 04`, `01` starts pairing and `04` requests
**position 4**. CU `0x4068–0x407A` saves pointers to command +2 in
direct RAM `21:22` and +1 in R6:R7. `0x40D0` tests +1. `0x40EE` reads
the second data byte into XDATA `0x073F`. `0x3B15` copies it to the last byte of D3.
The MU stores a nonzero position at `0x3EA4`. Position 4 sets bit 3
at CU `0x3C25`, consistent with the controller's A100 mask `0x0C`.

**Timers.** The periodic routine around MU `0x3963` decrements the ACK
resend counter (XDATA `0x06F4`) on every call. A prescaler at XDATA
`0x06E1` divides by 100 before the pairing window (XDATA `0x06DB`)
counts down. The same routine reloads blink counters with 12, 25, 50 and
500 or 5 ticks. The CU's wait at `0x3781` counts 675 cycles of a hardware
counter at XDATA `0xFF61/0xFF62` per unit and is called with 500 after the
ACK. The counter's clock is not known, so these counts cannot be turned
into milliseconds yet. At a hypothetical 1 ms base tick the active window
would be about 6 s, CU retries 100 ms apart and MU retries 150 ms apart.

## What is not established

- The base tick and the hardware counter clock, so the timer values in
  milliseconds.
- Registers `0xCB`, `0xCF`–`0xD1` and `0xD6`–`0xDD`, the
  bootloader protocol and the encryption key path
  (`Set Encry Key, MODE need to set`).
- Which physical gestures reach each pairing toggle.
- Behaviour on a real radio. Nothing here was exercised on hardware.
