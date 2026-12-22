# A100 V44 persistent settings

The controller keeps **user settings and five presets in separate flash pages**.
It reconstructs the partner list in RAM. The embedded DARR83 radio software
has its own persistent link and role records. A backup of the two controller
pages alone would therefore be insufficient to reconstruct a paired system.

This is a static trace of both V44 host updates and their identical D83
payload. Addresses in the tables are hexadecimal, ranges inclusive, numbers
in the value columns decimal unless prefixed with `0x`. Code addresses refer
to Atmel unless marked STM32 or D83. The updates contain code and factory
constants. No device flash was read or written for this analysis.

## Storage map

| Block | Atmel flash → RAM | STM32 flash → RAM | Bytes transferred |
|---|---|---|---|
| Settings | `0x3E800` → `0x20001324` | `0x0803E800` → `0x20000EBC` | 2048 Atmel, 1244 STM32 |
| Presets | `0x3F000` → `0x20000B24` | `0x0803F000` → `0x20001398` | 2048 each |

Atmel `0x319A8` reads 512 words via `0x3D938`. The three direct calls to
the page writer `0x378C0` come from settings save (`0x3CC16`), preset save
(`0x36798`) and preset clear (`0x3A622`). Changes to the settings buffer
can be coalesced. At `0x3B014` dirty value 1 waits over five seconds and 2
requests the next save. A RAM assignment alone doesn't guarantee a write.

STM32 `0x08012944` stages `0x4DC` bytes, then copies the `0x4CC` bytes
after the header to `0x200003D4`. For offsets ≥ `0x010` the live address is
`0x200003C4 + offset`. Save `0x08012AC4` reassembles the record, erases a
page and programs `0x4DC` bytes. Don't assume the rest of that page survives.

## Settings and factory defaults

All offsets include the 16-byte header. Words and floats are little-endian.
**Default** means assigned by `0x35A14` or `0x08012878`. A dash means no
assignment identified there. The routines update the existing buffers,
so a factory reset cannot be modeled by zero-filling a page.

| Offset | Default | Meaning and evidence |
|---|---|---|
| `000` | `0x5A` | Format marker, ASCII Z |
| `001–003` | — | Unknown |
| `004` | — | Set to 1 before save and restart at `0x3CF10` and `0x08012928`. Bootloader handling unknown |
| `005–00B` | — | Unknown |
| `00C` | — | STM32 `0x08012984` waits 500 ms and resets if this byte is `0xFF`, before normal validation |
| `00D–00F` | — | Unknown |
| `010` | 20 | Volume, setter `0x3961C` |
| `011` | 1 | `standbyflag`, getter `0x3DB18`, setter `0x3A054`, group 2 `0x0B/0C/0D`. Reported as `STBY`. The standby timer uses `0x8D/8E/8F` |
| `012` | 1 | `resetflag`, `0x39B28`. Gates name initialization at `0x3B494`. Timer 3 clears and saves it at `0x2F33E` if still set |
| `013` | 1 | Loudness, `0x39B88` |
| `014–023` | `A100 Speaker` + NUL | Inferred 16-byte allocation. Factory copy covers only 13 bytes. Runtime naming also uses the LS9 and `RevoxA100` plus serial (`0x3BE74`) |
| `024–02F` | — | Local serial. Setter `0x39680` clears 12 bytes, input length 9 at `0x32144` |
| `030` | 100 | Purpose unknown. The volume ceiling has a separate setter and marker below |
| `031` | 19 | Selected source, `0x396E4`. Examples include 4 Spotify, 17 preset, 19 Bluetooth, 25 AUX, 30 secondary, 31 URL |
| `032` | 0 | Zero-based preset 0–4. `0x39BE8` also accepts `0xFE` and `0xFF` as wrapping increment and decrement operations |
| `033` | 0 | `DisAutoSwitchAUX`, `0x39C48`. 1 disables automatic switching. Getter `0x3CF2C` folds values above 1 to 1 |
| `034–037` | 0 | `usetesturl` word. Store at `0x20828`, no immediate commit seen there |
| `038–41F` | 1000 zero bytes | Last source payload, including JSON. `0x3BEA4` clears it before accepting up to 999 bytes |
| `420–423` | — | Libre error counter. `0x3B4B8` increments it on timeout, `0x3215C` clears it |
| `424` | 1 | `Aux_High_Sens`, `0x392DC` |
| `425` | 0 | `bass_boost`, `0x39344`. Independent of the live subwoofer settings |
| `426` | 0 | `Mutiroom_Mode`, `0x3920C`, group 2 `0x47/48/49` |
| `427` | 0 | `OTA_Auto_flag`, `0x39274`, group 2 `0x44/45/46`. The >1 check at `0x3567A` precedes the reload |
| `428–42B` | — | D83 error counter, diagnostic at `0x324A0` |
| `42C–42F` | — | `libre_source_error_cnt`, `0x3913C`, timer 6 path at `0x341B2` |
| `430` | 0 | Power-on source, auto-on and shutdown bits, detailed below |
| `431` | 0 | `P100_LR_Invert_Flag`, `0x391A4`, group 2 `0x62` |
| `432` | `0xAA` | Volume ceiling marker |
| `433` | 100 | Maximum volume, `0x20A70` and `0x3D848` |
| `434` | 10 | D83 band. Subtract 10 for `D83Fre` 0 auto, 1 2.4 GHz, 2 5.2 GHz, 3 5.8 GHz. Getter `0x3C89C` repairs out-of-range values to 10 |
| `435` | 0 | `ConnectWifiFlag`, `0x390D4` and `0x3D858` |
| `436–437` | — | Unknown |
| `438–457` | First byte 0 | Cached SSID. Next pointer is 32 bytes later |
| `458–4D7` | First byte 0 | Cached Wi-Fi passphrase. At most 128 bytes before next field. Accepted string lengths unknown |
| `4D8–4DB` | — | Battery full voltage, float32. Store at `0x32172`, overwritten on load |
| `4DC–7FF` | — | Unidentified Atmel tail carried through a whole-page save. Outside the STM32 record |

The status builder at `0x2CE1E` calls the getter for `011` and sends it
as `STBY`. This explains why the flag stays at 1 during playback. Its
effect beyond reporting remains unknown. The same builder supplies
`Brightness` as a constant 70 at `0x2CE4E`, leaving `030` unidentified.

The LS9 update path around `0x2415C` compares the two cached Wi-Fi strings.
The reconnect path at `0x3A8CC` passes both pointers onward. Factory code
only writes the two leading NULs (`0x35A7E–84` and `0x080128D2–D6`).
**Treat even a reset page as private.** Old text can remain after a NUL.
The three counters have a separate clear path at `0x2D46A`.

### Load and repair order

1. At `0x319BA` the serial must contain nine bytes in `0x20–0x7F` followed
   by NUL. The RAM fallback is `SBID00000`. The serial check precedes the
   primary checks and can therefore affect a subsequent save.
2. Bad marker, volume >100, preset >4 or source >42 selects factory
   defaults, save and reread (`0x319E0`, `0x0801298C`). The explicit reset
  path separately clears all presets at `0x350AE` before applying defaults
   at `0x350B2`. A bad settings header alone doesn't select that path.
3. At `0x31A20` and `0x080129DA`, AUX sensitivity and Bass Boost above 1
   become **1**, even though Bass Boost defaults to **0**. A nonzero
   `41F` clears the whole source buffer. Source 30 becomes AUX (25).
4. Power byte `430` bits 0–5 select last source (0), presets (1–5),
   Bluetooth (6) or AUX (7). Value 8 passes validation but its purpose
   remains unclear. Bit 6 is auto-on (`0x22EE6`, `0x22EFE`), bit 7 records
   shutdown (`0x27616`, `0x3A3FE`, cleared at `0x2EF8C`). A selector above
   8 clears the **whole byte** and requests immediate save. A bad ceiling
   marker or maximum >100 restores **both** `0xAA` and 100 and requests
   immediate save.
5. `0x31A8E` and `0x08012A5A` write 12.5 V (`0x41480000`) into the live
   record on load. A stored calibration value alone won't override this.

See the [boot sequence](A100_BOOT.md#persistent-settings) for where this
runs relative to LS9 initialization and power transitions.

## Preset storage

Each of the five physical slots is **409 bytes** long. The two builds
round in a different order. Copying an Atmel page directly to STM32
would shift the last three entries.

| Controller | Start calculation for index i = 0…4 | Slot offsets | Outside slots |
|---|---|---|---|
| Atmel | `i * floor(2048 / 5)` | `000 199 332 4CB 664` | `7FD–7FF` |
| STM32 | `floor(i * 2048 / 5)` | `000 199 333 4CC 666` | `332 665 7FF` |

- **Address calculation.** Atmel `0x3294C` builds 3i, 51i, then 409i.
  Write `0x36762` and clear `0x3A5F4` agree. STM32 shifts i left 11 and
  divides by 5 via `0x080050E8` at read `0x08012B5E`, list `0x08012B9A`,
  clear `0x08012C46` and write `0x08012D86`.
- **Format.** Slots hold NUL-terminated JSON with fields such as `index`,
  `Current Source`, `url`, `title` and `albumUrl`. See the playback parser
  `0x31070`. The writer rejects inputs longer than 407 bytes before any
  substitution (`0x3673C`, `0x08012D40`). For Spotify source 4, missing
  or very short URLs can select the last source buffer and update its
  index (`0x3B2DC`, `0x3374C`, `0x3679E`). The writer clears the slot,
  copies the string and commits the whole page.
- **Protocol.** `0x022D` reads the index at frame byte 5 (`0x22BFC`).
  `0x022F` passes that index and the text beginning at byte 6 to the
  writer (`0x22798–0x227AA`), then continues into the list handler.
- **Empty page.** Byte `7FF` equal to `0xFF` triggers empty handling.
  Atmel startup `0x3A640` zeroes RAM in that case but then **rereads**
  flash at `0x3A686`. Read and write check the marker again. STM32
  `0x08012CC0` conditionally zeroes RAM and falls through to a page
  commit. Atmel clear `0x3A5EC` clears one slot for 0–4 or the entire
  page for larger arguments.
- **Numbering.** `getpreset N` subtracts one (`0x2073A`). 1–5 select
  individual slots. 6 and the no-argument branch select internal index 5.
  This builds a list, as does group 2 `0x30` via `0x227DE`. The loop
  takes slots whose first byte is 1–126, inserts commas and brackets,
  and returns `[]` for an empty list. `0x3AC48` sends `0x022E` for an
  individual entry and `0x0231` for the list. Only the empty list has
  been verified on a speaker.

## Pairing records

### Controller RAM

The Atmel startup path clears 49 bytes at `0x20001B8C` and 50 bytes at
`0x20001B58` (`0x35648`, `0x35654`). STM32 clears matching structures at
`0x200023CA` and `0x20002398` (`0x08010A7A`). These lie outside both
page buffers. No serialization of these structures to either controller
page was found. The following **relative** offsets come from Atmel.

| A100 partner | Subwoofer | Meaning |
|---|---|---|
| `00–08` | `00–08` | Nine-byte peer serial. `09–0B` separate it from the name |
| `0C–1B` | `0C–1B` | Name area. Full reports copy 15 and 12 bytes respectively (`0x2AAAC`, `0x2A92C`) |
| `1C` | `1C` | Link present |
| `1F` | — | Wired P100 sense in the A100 structure |
| — | `1D–1E` | Older service shell fields, including shell volume at `1E` |
| — | `1F–21` | Crossover, phase, sign-and-magnitude gain. Bit 7 is the sign |
| — | `22` | Initialized to 3 at `0x35694`, meaning open |
| — | `23–24` | D83 then MCU version, by diagnostic argument order at `0x2A99E` |
| `21` | `25` | Full information received |
| `22–23` | — | Battery and submessage `0x0C` value |
| `24–2C` | `26–2E` | Second ID area used for targeted clear (`0x39F9C`) |
| `30` | — | Status from submessages 1 and 2 at `0x2ACA4` |

Unassigned offsets remain unknown. Atmel `0x2B350` tests status byte
`0x20001BC5` against `0x0C` for an A100 and bit 0 for a subwoofer.
`0x2B3AA` retries missing information. `0x3B05C` invalidates the presence
and info flags. In [offline V44 replay](CONTROLLER_REQUIREMENTS.md#link-loss-and-recovery),
an empty A7 mask cleared both flags while the old name and serial remained
in RAM. The app restart cleared the identity bytes too. After the radio
reopened, a synthetic peer restored [the app's partner list](PROTOCOL.md)
through the information exchange, without another pairing command.

### D83 nonvolatile storage

Both controller images embed the same 100,272-byte radio update at file
offset `0x26C` (Atmel) or `0x1ADF3` (STM32). Inside that update, map the
MU image at `0x3100` and the CU image at `0x10100` separately to 8051
code address `0x2000`. Their version strings identify V1.01.16 MU and CU.
The little-endian address constants below are in 8051 code space. The
storage they point to is **outside** the radio update.

| D83 storage base | Purpose | MU pointer and references | CU pointer and references |
|---|---|---|---|
| `0x1D000` | MU link identifier (COCO) | `9130` read `42BA`, write `43C2` | — |
| `0x1E000` | CU link identifier (COCO) | — | `A386` read `47E7`, write `48F2` |
| `0x1F000` | Shared role and configuration | `9124` read `36F3`, write `3D8E` / `3DB6` | `A37A` read `3677`, write `41D1` / `41F9` |

The MU scan routine `4153` receives 5, adds 3 for a stride of 8 and
divides `0x1000` by 8. This gives **512 positions per 4 KiB block**.
It advances past zero markers to the first nonzero one. `422D` reads
the preceding slot using `base + (next - 1) * 8`. The writer at `4314`
wraps to position zero and requests erase when the next index equals
511. The transfer length is stride minus 2. The lower-level writer
appends a two-byte additive checksum after the six data bytes.

| Byte | COCO record | Shared configuration record |
|---|---|---|
| `0` | Zero marker | Zero marker |
| `1` | Fallback `0x80` | `0x12` on SET MU, `0xAB` on SET CU |
| `2` | COCO low byte | `0x1E` in both role command paths |
| `3` | COCO middle byte | Low nibble speaker type 0 or 1. High nibble CU band selection |
| `4` | COCO high byte | Position. MU accepts 1–8 on load and repairs other values to 2 |
| `5` | `0xAA` written | `0xAA` written |
| `6–7` | Little-endian checksum | Little-endian checksum |

**Checksum.** MU `0x7A76–0x7AD4` and CU `0x8D00–0x8D5E` start with 1,
add each unsigned byte of the body including the marker and trailer,
then write the low byte followed by the high byte. MU `0x7988–0x79C0`
and CU `0x8C12–0x8C4A` compare the sum on read. A failed link-record
read selects the fallback at MU `0x42D5` or CU `0x4802`. No backward
search for an older valid record was seen. The bootloader's separate
reader at `0xA554` requests only six bytes and uses the role byte
directly. A checksum failure and an empty journal are different cases.

**Other storage.** MU `0x7ADF` writes eight bytes from XDATA `0x1026`
to `0x2000`. CU `0x8D69` uses XDATA `0x10B5` and `0xF000`. The update
contains an example at `0x2000` whose eight bytes sum to 382 and whose
stored checksum is 383. The corresponding CU area is erased in this file.
These records sit outside the [loaded code ranges](D83_RADIO.md#layout).
They use the same sum with a longer body, separate from the slot journals.

**Shared settings.** CU `0x36AF` splits byte 3 and `0x377B` applies
the high nibble through the band table. On a changed band, the `0xCD`
handler calls `0x34C2` to replace the high nibble while keeping the low
one. The speaker type path at `0x34AF` preserves the high nibble instead.
Both converge on `0x37DA` and save the link record before the shared
record. Byte 2 also has a consumer. MU `0x4A5C` and CU `0x4FF8` select
`0x27` if present or `0x1E` otherwise for the application configuration.

MU `42A1` loads XDATA `06EB`, with fallback `80 FF FF FF` at `06EC–06EF`.
`4433` assembles the three identifier bytes, `4481` programs `FC75–FC77`
and `44C1` stages the inverse path to `43B0`. CU counterparts include
`47CE`, `4929`, `4973` and `49B3`. The shared record uses XDATA `06F6`.
MU `372B–375D` unpacks type and position, `3D50` changes type, and
`3EA4–3EC4` records position on pairing. The role values follow the
`CMD SET MU` and `CMD SET CU` log branches at `3D74–3DD2`.

A zero marker alone doesn't prove a valid pairing. For an empty block
the observed read arithmetic subtracts one even for next index zero.
The offset calculation retains only the low 16 bits before adding the
base (MU `0x427C`, boot `0xA5B9`). Physical address wrapping, a fully
occupied block and recovery after interrupted writes remain unverified.

The pairing exchange that fills these records (`UNIQUE_KEY`, ACK,
`PAIR_FINISH`) and the identifier backup used on timeout are described in
[D83 Kleernet radio firmware](D83_RADIO.md#pairing-exchange).

## Offline checks

Run `pytest -q tests/test_a100_settings.py` for synthetic cases and, when
the two private [V44 host images](A100_BOOT.md) are available, checks
of their hashes, factory save calls, factory name and D83 pointer references.

The [read-only summarizer](../tools/a100_settings.py) accepts individual
blocks, with offsets relative to the start of each file. Example usage
with private files kept outside the repository follows.

```sh
python3 tools/a100_settings.py settings /path/to/settings.bin --model atmel
python3 tools/a100_settings.py presets /path/to/presets.bin --model stm32
python3 tools/a100_settings.py journal /path/to/one-d83-block.bin
```

The settings report compares only explicit defaults. It shows raw flags
before load repairs. Preset states describe JSON structure, without trying
to play or validate a source. The journal check counts leading zero markers,
unexpected trailers and checksum errors. It reports the last occupied
slot's checksum separately, or null for an empty prefix. It makes no
pairing decision. No names, serials, Wi-Fi strings, preset contents or
link identifiers are printed.
