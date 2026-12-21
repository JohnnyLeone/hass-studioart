# D83 Kleernet radio firmware

The A100's Kleernet module ("D83") runs **8051 code from a DARR83 SDK**.
Both A100 V44 host updates carry the same 100,272-byte radio update. It holds
a bootloader and two application images, one for each radio role. This page
reconstructs their layout, the pairing exchange between two radios and what
the A100 controller sees of it. Storage records are in
[A100 persistent settings](A100_SETTINGS.md#d83-nonvolatile-storage).

This is a static trace of the update. No radio was read, written or
reflashed. Code addresses are 8051 code addresses with each application
image mapped at `0x2000`, XDATA addresses are marked as such.

```sh
python3 tools/d83_image.py fw/host-images/A100_ATMEL_host.bin
```

The [offline tool](../tools/d83_image.py) checks the host image hash, splits
the update, lists each log string with the code that loads its address and
decodes both command switches into the register table below.

## Layout

| Part | Offset in the update | Size | Identification |
|---|---|---|---|
| Bootloader | `0x0000` | 12,544 bytes | `DARR83_CU-MU_BOOTLOADER_7674_01.00.22` |
| MU application (secondary) | `0x3100` | 53,248 bytes | `Revox WA400&200 V1.01.16_MU` |
| CU application (chief) | `0x10100` | 34,480 bytes | `Revox WA400&200 V1.01.16_CU` |

Both applications start with `LJMP 0x2149` at `0x2000` and report
`DARR83_SDK_Version_0.48l` and a build of **16 April 2019, 10:05:35**. The
version strings name Revox's WA400 and WA200 wireless products, so the A100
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
| `0x10 0xD3` | CU → MU | `UNIQUE_KEY`: three key bytes from XDATA `0x1335`. A zero key is replaced by 1 | CU `0x3AE3` |
| `0x10 0xD4` | MU → CU | ACK | MU `0x3F49` |
| `0x10 0xD5` | CU → MU | `PAIR_FINISH` | CU `0x449B` |

```
CU                                  MU
Pair Start                          Pair Start  (timeout 120 ticks)
state 2: send UNIQUE_KEY  ───────▶  state 2: take key as link identifier,
                                             store position (XDATA 0x073D)
                          ◀───────  send ACK, state 3
state 2: on ACK                     state 3: resend ACK every 150 ticks
send PAIR_FINISH          ───────▶  on PAIR_FINISH: program identifier
wait 500 ms, program identifier              (XDATA 0xFC75–0xFC77), state 0
"Pairing success", Pair Stop        "Pairing success", Pair Stop
report ? A3 02                      report ? A3 02 <position>
```

On the MU:

- **Key.** `0x3E49`–`0x3E8E` combine the received bytes into the three-byte
  link identifier ("COCO"), kept at XDATA `0x1326`. The previous identifier
  is backed up at XDATA `0x1322`.
- **Position.** The fifth byte of the received record becomes the position
  (`pair sucess with position=`). Zero is logged separately.
- **Timeout.** When the window counter at XDATA `0x06DB` runs out in state 3,
  `0x3A1B`–`0x3A49` restore the backed-up identifier, return to state 0, set
  bit 6 of XDATA `0xFC1C`, stop pairing, log `Pair NG` and report failure.
- **Window.** `Pair Start` (`0x3FC8`) sets bit 3 in the flags at XDATA
  `0x131D` and loads 120 into the window counter. A role byte at XDATA
  `0x1337` decides whether the radio starts in state 1. `Pair Stop`
  (`0x4024`) clears the flag again.

The CU acts on the ACK at `0x448C` only in state 2. It sends `PAIR_FINISH`,
waits 500 ms (`0x3781` with `0x01F4`), programs its identifier from XDATA
`0x1335` (`0x49B3`, `0x4973`), logs `Pairing success`, stops pairing and
reports success.

The tick length was not determined, so the 120 and 150 tick values have no
time unit yet.

## Reports to the A100

The radio builds reports for the controller in XDATA `0x06FF` as
`FF <length> 3F <code> <payload>` and passes that buffer to the sender.
The A100 sees them as the [`?` status reports](HARDWARE.md#controller-firmware-image).

| Report | Payload | Built at | Meaning |
|---|---|---|---|
| `? A2` | `03` … | MU `0x3F59` | Status, length 3 |
| `? A3` | `02`, position | MU `0x3F1A`, CU `0x44DE` | Pairing succeeded |
| `? A3` | `01`, position | MU `0x3A43`, `0x3CC9` | Pairing failed (`Pair NG`) or stopped by `C1 00` |
| `? A3` | `03`, position | MU `0x3CD4` | Pairing started by `C1` with non-zero data |
| `? A4` | `02`, position | MU `0x3A77` | Link up, after an `11 12` message in the host buffer |

The controller's `0xA3` handler logs `D83_pairing...Position:%d`,
`D83_pair_success` and `D83_pair_stop`, which fits these payloads.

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
| `0xC1` | `0x3CB8` | `0x40D0` | Data ≠ 0: Pair Start, report `? A3 03`. Data 0: stop, report `? A3 01`. The CU keeps the first data byte at XDATA `0x073F` |
| `0xC2` | `0x3CDC` | `0x40FF` | Reset the link identifier to its default (`coco set to default`): unpair |
| `0xC3` | `0x3D36` | — | Not identified |
| `0xC5` | `0x3D4A` | `0x414C` | Not identified |
| `0xC7` | — | `0x4152` | Not identified |
| `0xC8` | `0x3D50` | `0x4197` | Speaker type (`speaker type set to`), type nibble of the shared record |
| `0xCA` | `0x3D74` | `0x41B9` | Role: data 0 → CU (shared record byte 1 = `0xAB`), otherwise MU (`0x12`). The following `0x1E` is stored as record byte 2 |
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

The pairing toggle at `0x39D08` uses the controller's pairing state and a
role byte (`0x3D6A0` tests it for 1). In the idle state it either sets the
MU role, starts pairing, or removes an existing link. In the other states it
cancels. `0x3A43C` is a second entry with a force argument. Callers include
the binary handler (`0x22CDE`) and `0x2ED08`. The exact role byte meaning
and which user action reaches each caller were not traced.

**Positions.** The CU's `UNIQUE_KEY` message is `10 D3`, three key bytes,
then XDATA `0x073F`, the first data byte of `0xC1`. The MU stores that byte
as its position (`pair sucess with position=`). Because the A100 always
starts pairing with `C1 01 04`, a partner paired by an A100 gets position 1.
The MU accepts positions 1–8 from storage, which leaves room for larger
systems such as the WA400/WA200 this firmware was written for. The second
byte, 4, is not used by this path.

**Timers.** The periodic routine around MU `0x3963` decrements the ACK
resend counter (XDATA `0x06F4`) on every call. A prescaler at XDATA
`0x06E1` divides by 100 before the pairing window (XDATA `0x06DB`)
counts down. The same routine reloads blink counters with 12, 25, 50 and
500 or 5 ticks. The CU's wait at `0x3781` counts 675 cycles of a hardware
counter at XDATA `0xFF61/0xFF62` per unit and is called with 500 after the
ACK. The counter's clock is not known, so these counts cannot be turned
into milliseconds yet. With a 1 ms base tick the pairing window would be
12 s and the ACK would repeat every 150 ms. That is an assumption.

## What is not established

- The base tick and the hardware counter clock, so the timer values in
  milliseconds.
- Registers `0xC3`, `0xC5`, `0xC7`, `0xCB`, `0xCF`–`0xD1` and `0xD6`–`0xDD`, the
  bootloader protocol and the encryption key path
  (`Set Encry Key, MODE need to set`).
- Which A100 user actions reach the pairing toggle, and the role byte it
  tests.
- Behaviour on a real radio. Nothing here was exercised on hardware.
