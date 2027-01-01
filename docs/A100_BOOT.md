# A100 V44 controller boot and power states

The controller starts the audio path after the LS9 announces
`UART_READY`. Wi-Fi association and Kleernet pairing can finish later.
An app restart cycles the speaker hardware while the MCU continues to
run. A controller reset, a standby wake and a wake from MCU sleep each
take a different path.

This reconstruction starts at the application reset vectors. The private
update images omit the preceding bootloaders. The [saved USB restart](HARDWARE.md#a100-restart-observed-over-usb)
and [LUCI capture](HARDWARE.md#traffic-observed-on-the-link) cover a running
Atmel speaker. Cold start, battery sleep, recovery and the STM32 comparison
come from static analysis. GPIO levels describe register writes. The
electrical loads, rail voltages and actual rise times remain unmeasured.

**Treat the rear pinhole as destructive on V44.** A single brief press
on the test A100 was followed by loss of network access and a default
name. See the [live observation](HARDWARE.md#a100-rear-button) and
[factory reset path](#recovery-paths). Avoid it for restarts or USB boot.

## From reset to the main loop

Addresses are absolute. Clear bit 0 of Thumb function pointers for
disassembly. The two builds organize RAM differently.

| Landmark | Atmel | STM32 |
|---|---|---|
| Application base, initial SP | `0x2800`, `0x20007FF0` | `0x08005000`, `0x20006180` |
| Reset code → main | `0x3B0EC` → `0x35474` | `0x080050CC` → `0x0801803C` |
| Power byte | `0x20000151` | `0x2000034D` |
| Reset mode byte | `0x2000015B` | `0x20000357` |
| Sleep request / RTC marker, 32 bits | `0x20000168` | `0x20000364` |
| LS9 startup phase byte | `0x20000000` | `0x20000D6C` |
| Power dispatcher | `0x2EE7C` | `0x0800CBB8` |
| Loop body | `0x39F40` | `0x08016214` |

**Atmel startup.** The two initial indirect calls resolve to a return
stub at `0x3782E`. At `0x37950` the runtime clears
`0x20000000`–`0x20003473`, then walks 52 descriptors at `0x27F50`.
Each consists of destination, byte count and copy flag. Forty zero ranges
and twelve inline copies end at the zero pair at `0x28454`. Advance past
copy data on a four-byte boundary. The reset handler writes `0x2800` to
VTOR at `0xE000ED08`, runs the initialization array via `0x3B17C` and
calls main at `0x3B110`.

**STM32 startup.** `0x08011B64` resets clock configuration. The runtime
at `0x080050B8` loads SP and calls `0x08005CF0`. The two descriptors at
`0x0803895C` expand 528 bytes into RAM at `0x200000B8` and clear
`0x5EB8` bytes starting at `0x200002C8`. Main copies the first 184 bytes
from `0x08005000` into the reserved RAM below that data, then selects
SRAM mapping with the low two bits at `0x40010000`. This accounts for
all 46 vector slots. The register addresses match the
[STM32F0 peripheral map](https://github.com/STMicroelectronics/cmsis-device-f0/blob/master/Include/stm32f091xc.h#L566-L621).
The exact part number remains open.

### Peripheral initialization

The Atmel board routine starts at `0x3BCD4`. Its calls appear below in
execution order. The [pin map](HARDWARE.md#controller-firmware-image)
has bus addresses, routing pins and the inferred device roles.

| Step | Atmel V44 evidence |
|---|---|
| Flash and pins | Set NVMCTRL + 4 to `6`. `0x34A34` sets directions, output latches, input buffers and pin multiplexers. |
| Clocks | `0x3256C` configures SYSCTRL and GCLK, reads calibration at `0x806024/28`, writes DFLL multiplier word `0x040105DC` and APBC mask `0x100C0`. `0x3DB9C` writes `0x82` to NVMCTRL + 4. `0x331FA` returns immediately. |
| Millisecond tick | `0x3C974` sets SysTick reload to 47,999 and control to 6. Main starts it at `0x3D6F0` after board init. Handler `0x3D3C8` increments `0x20003A28`. Delay `0x3D178` services the watchdog while waiting. |
| UARTs | `0x3A0B0` sets up SERCOM5 for service, then `0x3A10C` configures SERCOM4 for LUCI. Both write baud value `0xF62B`. |
| Battery ADC | `0x37E30` loads calibration and selects PA10 / AIN18. `0x3D350` enables conversion hardware and `0x3D380` triggers sampling later. |
| Interrupts | `0x3A8DC` enables interrupts and NVIC lines 3, 4, 11 and 12. The vectors point to RTC `0x3CBC4`, EIC `0x3CA04`, LS9 RX `0x399A0` and service RX `0x3A220`. |

STM32 main calls flash/tick setup `0x0800BDD0` and clock setup
`0x08011AEC`, enables interrupts, then calls GPIO `0x08010784`, DMA
clock/IRQ setup `0x0801075C`, USART1 `0x080109E4`, USART3 `0x08010A1C`,
ADC `0x080106DC`, independent watchdog `0x08010928` and RTC
`0x08010954`. Both serial configurations set `225 << 9` (115,200).
IRQ 27 reaches the small service ring through `0x0801281C`. IRQ 29
reaches the large LS9 ring through `0x08012824`. The ring sizes and
order at `0x0800CB70` agree with the Atmel build.

### Board startup policy

1. Main prints the identification banner, calls action 0 to establish a
   closed baseline, then prepares the ADC and UART queues. Atmel
   `0x3D838` includes `0x3B6F0`, which creates the 4,096-byte LS9 and
   512-byte service rings and enables receive interrupts on both UARTs.
2. After 200 ms, `0x3DC78` → `0x3D718` → `0x31F24` checks the touch
   controller over the panel bus. Main loads settings, classifies the
   reset and reads the preset block, in that order.
3. At `0x354B6`, a high PB23 input, a nonzero reset mode or a stored
   power byte with its top two bits equal to `01` selects panel startup.
   The controller sets state 1, logs `READY_CHIP_INIT`, raises PA02,
   waits 100 ms and initializes the LED driver at `0x3A9CC`. That routine
   raises PA21 and waits another 1,000 ms. Otherwise `0x35524` sets
   state 1 and requests immediate sleep, skipping the panel sequence.
   STM32 checks PA15 and raises PC14 at `0x080180AA`–`0x080180F2`.
4. Atmel retriggers the ADC, prints the startup tick, enables the watchdog
   at `0x3CCA4` and sets both EIC interrupt and wake masks to `0xC0`
   for PB22 and PA23. From `0x35512` it repeats the loop body followed
   by watchdog service. STM32 repeats the same pattern at `0x080180F4`.
5. In state 1 the key handler synthesizes key `0x13` for a nonzero
   reset mode or the same stored `01` bit pattern (`0x27528`,
   `0x08011F04`). The adapter input alone can light the panel without
   starting the LS9. Key `0x13` selects action 1 while the state is ≤1.

Atmel `0x39E88` evaluates [PM.RCAUSE](https://github.com/arduino/ArduinoModule-CMSIS-Atmel/blob/master/CMSIS-Atmel/CMSIS/Device/ATMEL/samd21/include/component/pm.h#L449-L460)
in priority order (SAM D21 header shown; the SAM D20 uses the same reset
cause bits). Power-on or brownout (`mask 0x07`) clears the saved
reset flag at settings offset `0x12`. Watchdog or system reset (`0x60`)
runs a volume sanity check and sets mode 2. External reset (`0x10`)
sets mode 1. These modes are separate from the power byte.

### Persistent settings

The [V44 settings map](A100_SETTINGS.md) covers factory assignments,
boot repairs, the two preset layouts and the radio's pairing records.

The Atmel read at `0x319A8` passes 512 **words**. Helper `0x3D938` shifts
the count left twice. The matching save at `0x3CC04` → `0x378C0`
uses 32 transfers of 64 bytes. This explains how the power flag can
survive a restart even though it sits beyond the first 512 bytes.

| Data | Atmel | STM32 |
|---|---|---|
| User settings | `0x3E800`–`0x3EFFF` → `0x20001324` | `0x08012944` reads `0x4DC` bytes from `0x0803E800` into `0x20000EBC`, then copies `0x4CC` bytes past a 16-byte prefix to `0x200003D4` |
| Power flag | RAM `0x20001754`, offset `0x430` | RAM `0x200007F4`, offset `0x420` after the prefix |
| Presets | `0x3F000` → `0x20000B24` at `0x3A640` | `0x0803F000` → `0x20001398` at `0x08012CC0` |

Both power flags resolve to flash offset `0x430` within the settings
block. Bits 0–5 hold the power-on source, bit 6 participates in auto-on,
and bit 7 records a shutdown. Atmel checks magic `0x5A`, volume ≤100,
preset index ≤4 and source ≤42 before accepting the primary record.
Failure enters the defaults routine at `0x35A14` and rereads the block.
The delayed save loop at `0x3B014` waits over five seconds for dirty
flag 1, while flag 2 requests an immediate save.

## Power transitions

The state byte records five values. The hardware dispatcher accepts six
actions. In particular, action 0 runs both at reset and after shutdown,
and leaves the state byte to its caller.

```mermaid
stateDiagram-v2
    [*] --> Off : reset, initialize board and close outputs
    Off --> Starting : key 0x13 or app restart
    Starting --> Active : UART_READY then more than 2 s
    Active --> Standby : timer 9 or inactivity
    Standby --> Active : resume
    Active --> Off : power off
    Standby --> Off : power off or battery timeout
    Active --> Starting : LS9 recovery
    Off --> Sleeping : battery idle or startup sleep request
    Sleeping --> Off : wake and rebuild peripherals
    state "0 · Sleeping" as Sleeping
    state "1 · Off, MCU running" as Off
    state "2 · Starting" as Starting
    state "3 · Active" as Active
    state "4 · Standby" as Standby
```

The table gives the actual case bodies. Atmel indexes six pointers at
`0x2FFAC`. STM32 indexes halfword offsets at `0x0800CBCC`, with branch
stubs at `0x0800CDC6` and `0x0800CDC4` for the final two cases.

| Action | Atmel | STM32 | State write and callers |
|---|---|---|---|
| 0 Close | `0x2EE8A` | `0x0800CBD4` | No state write. Main, power-off key handler and app restart |
| 1 Open | `0x2EF0C` | `0x0800CCAA` | Write 2. Power-on key handler and app restart |
| 2 Wait | `0x2EF9A` | `0x0800CD5E` | Log `READY_WAIT` only. No direct caller found in either build |
| 3 Finish | `0x2EFA4` | `0x0800CD66` | Write 3 before initializing audio. Called from LS9 phase 21 |
| 4 Standby | `0x2F02A` | `0x0800CDDC` | Write 4. Timer 9 or inactivity |
| 5 Resume | `0x2F056` | `0x0800CE10` | Write 3 at the end. Wake routine checks for state 4 |

### Output order

**Close.** Atmel services the panel, clears all 21 scheduler slots
(`0x3D338`), asserts amplifier mute and sets PA18 low, PA08 high, PB07
and PB08 low. After 100 ms it lowers PA17, PA16, PA19 and PA03. After
another 100 ms it lowers PA01, PB30, PA11, PA08, PB09 and PA04. It logs
`close POWER` and calls `0x35618`. That shared routine resets runtime
records, reloads settings and seeds the inactivity interval to 300,000 ms.

**Open.** Each row follows the previous one. Times are explicit software
waits, excluding calls, logging and scheduler latency.

| Operation | Atmel | STM32 | Wait afterward |
|---|---|---|---:|
| Set state 2, service panel and mute amplifier, raise first pair | PA01, PB30 | PC13, PB5 | 100 ms |
| Raise next output | PA11 | PA4 | 100 ms |
| Raise next output | PA19 | PC7 | 100 ms |
| Next group | `0x38232` returns immediately, PA03 high | PC1 and PC15 high | 100 ms |
| Final group | PA18 low, PA08 and PA17 high | PC6 low, PA5 and PB15 high | 100 ms |
| Close radio driver, initialize LS9 interface | PA16 and PB08 low, PB07 low then high | PB14 and PC3 low, PC2 low then high | 200 ms **inside** the low pulse |
| Reset runtime records and log `Open POWER` | `0x35618` | `0x08010A58` | 400 ms |

The LS9 initialization routine at `0x3A790` clears the link phase via
`0x38D6C`. The open case ends by clearing bit 7 of the power flag and
marking a change for delayed saving. The MCU can now service UART traffic
in state 2. The matching STM32 pulse is at `0x0800FD60` → `0x0800FF48`.

**Standby and resume.** Action 4 mutes the DSP, waits 100 ms, mutes the
amplifier, waits 100 ms and lowers the first pair. The LS9 still answered
network requests [during this test](HARDWARE.md#power-actions-on-v44).
The pair therefore cannot be identified as the sole LS9 supply.
Action 5 waits 100 ms, reopens the radio driver if closed, raises the
pair, waits 100 ms, releases amplifier mute, waits 100 ms and releases
DSP mute. It restores state 3 and refreshes the activity timestamp.
The resume path skips the full DSP download.

## LS9 handshake and audio startup

The main loop is cooperative. Atmel `0x39F40` first handles sleep and DSP
maintenance. States 2–4 additionally service the radio, source and
inactivity checks, app work, playback and timer scan. The common tail
drains LUCI input, advances the LS9 phase, processes keys and touch,
updates the battery, polls the service console, saves pending settings
and refreshes the panel. This order lets a UART message advance startup
within one loop pass. Blocking delays still service the watchdog.

| Phase | Atmel `0x36BAC` and STM32 `0x0800FC7C` |
|---|---|
| 0 → 20 | Receiving LUCI message ID `0xAAAA` (`UART_READY`) writes 20 at `0x23D9A` or `0x0800F22E`. The remote ID in every UART header is also `0xAAAA`. Only the message ID selects this handler. |
| 20 → 21 | Record the tick at `0x200038C4` or `0x200000C8` and increment the phase. |
| 21 → 22 | After **more than 2,000 ms**, log `LS9 Reboot OK` and call action 3 via `0x3B470` or `0x0800FB2C`. Record a fresh tick after the blocking audio and radio setup returns. |
| 22 → 23 | After another **more than 2,000 ms**, arm timers 2, 7, 1, 3 and 4 in that order. |
| 23 | Run steady playback and source checks at `0x321C0` or `0x0800AFC8`. |

The ready handler sends jobs `0x20`, `0x57`, `0x62`, `0x3F`, `0x54`
and then processes the stored volume. The [observed order](HARDWARE.md#traffic-observed-on-the-link)
is host version, device name, network interface, LS9 version, MACs and
volume. A changed network status takes a separate path at `0x23CAE`.
When the interface is connected, `0x3B842` arms tunnel timer 8.

**Inside action 3 on Atmel**

1. Clear transient flags and read PA09 for `SPEAK_DEC` at `0x2EFC2`.
   PA08 has been high since action 1. The separate on-demand probe at
   `0x37390` has its own 100 ms wait.
2. `0x3D2D8` calls `0x3A92C` (`DSPD para init`), then passes mode 0
   to `0x37098`. The [DSP selector](HARDWARE.md#a100-dsp-chip-and-programs)
   releases the bus, loads DSP20E twice with a 100 ms gap, restores
   tone, channel, stereo, loudness, volume and delay, and routes the
   source. After 200 ms it releases amplifier mute.
3. Reassert DSP mute, lower PA08, set delay 912, update the tick and
   log `READY_FINISH`. The state byte has been 3 since entry. Neither
   the state change nor this log guarantees audible playback.
4. `0x3CF48` lowers PA16 and PB08 for 1,000 ms. `0x39414` raises PA16,
   resets the radio records, waits 100 ms, drives PB08 low, waits
   100 ms and raises PB08. It marks the driver open. Pairing and any
   later switch to mono happen asynchronously.

**Check against the saved restart.** Times below are seconds from the
app request on the USB host. The volume log is a proxy for the ready
handler. The USB capture does not timestamp the incoming UART frame.

| USB milestones | Observed gap | Firmware explanation |
|---|---:|---|
| `close POWER` 2.535 → `Open POWER` 3.282 | 747 ms | Five 100 ms steps and the 200 ms pulse, plus other work |
| `Open POWER` 3.282 → `Power_On_Flag:64` 3.680 | 398 ms | 400 ms delay before clearing bit 7 |
| `normal volume 27` 38.513 → `LS9 Reboot OK` 40.519 | 2,006 ms | Phase 21 gate |
| `DSP20E Init` 41.203 → second init 41.967 | 764 ms | Second program download plus the 100 ms gap |
| `READY_FINISH` 42.221 → `WLS drv Open` 43.415 | 1,194 ms | 1,000 + 100 + 100 ms |
| `WLS drv Open` 43.415 → `D83_link_ok` 46.466 | 3,051 ms | Observed link time, variable |

## Recovery paths

**Missing network status.** After the phase 22 delay, timer 7 requests
`netstatus` every 20 seconds, up to four times per arm. Each incoming
`0x7C` at `0x23C6C` rearms both timer 7 and the 60-second one-shot
timer 1, even if the status is unchanged. Timer 1 can therefore start
earlier than phase 22. Its callback at `0x2F338` enters `0x3B4B0`,
selects controller source 25, increments a counter, pulses PB07 through
`0x3A790`, reloads runtime records, waits 200 ms, logs `Libre rst` and
sets state 2. A replacement LS9 needs to keep answering status polls.
On a cold start with neither `UART_READY` nor `netstatus`, the open
case alone does not arm this recovery timer. No unconditional first
handshake deadline was established.

**Other startup timers.** Timer 2 is periodic with an empty callback.
Timer 3 clears and saves the reset flag after ten seconds if still set.
Timer 4 evaluates the power-on source after three seconds when the
source byte at `0x20000031` is zero. Its low-six-bit choices include
presets 1–5, Bluetooth 6 and Analog IN 7, with further input checks.
See the [timer decoder](HARDWARE.md#controller-timers-on-a100-v44).

**LS9 reboot request.** LUCI `0x72` enters `0x24000`. It initializes the
LS9 interface, closes the radio driver, waits 1,000 ms, mutes the
amplifier, waits 200 ms, initializes the LS9 interface again, resets
runtime records, waits 200 ms and clears the timer slots. It writes
state 2 directly. This path includes two additional 200 ms PB07 pulses.

**External reset on Atmel.** In the radio loop at `0x34060`, mode 2
is cleared. Mode 1 waits for state 3 and either a nonzero radio version
byte at `0x20001BC1` or over 30 seconds since the finish timestamp.
The branch at `0x35076` clears the mode, issues the radio's `C2` link
reset via `0x38AC4`, waits 500 ms, calls the D83 update routine
at `0x32A30`, then calls `0x3A5EC(5)`
to clear the whole preset block and calls `0x35A14` for defaults.
It sends LUCI job `0x23` (`FACTORY_DEFAULT`), waits five seconds, sends
job `0x0B` (shutdown) and eventually returns to state 2. Which physical
reset sources reach this branch through the missing bootloader is unknown.
An [offline replay](CONTROLLER_REQUIREMENTS.md#radio-report-replay) with
external reset and a synthetic version 3 report reached the radio reset
and update attempt. This replay used no physical hardware.

`test_v44_reset_decision` runs the V44 selector and radio-loop decision
directly. With mode 1 and state 3, version 0 waits at 30,000 ms and
proceeds at 30,001 ms. Version 3 proceeds immediately. With the radio
update stubbed to return and settings calls intercepted, both positive
cases reach the LUCI serializer with type 2, message `0x96`. The test
stops there. It does not model the bootloader, button wiring or an
actual radio update.

The [A100 manual, p. 6](https://support-revox.de/download/166/studioart-a100-english/1249/en-user-manual-studioart-a100_v1-8m2.pdf#page=6)
describes the recessed rear reset as retaining Wi-Fi and audio settings.
That conflicts with the observed loss of connectivity. The physical
reset cause and any connection to LS9 boot selection remain unverified.
For passive captures,
`tools/playback_timing.py` recognizes the decimal `CSR` value and the
three V44 reset messages. `mcu_factory_request` marks the log after job
`0x23`, without confirming completion. Check the Linux boot ID separately.

## Shutdown and wake

* **Standby.** An app countdown or Standby now arms timer 9. On expiry
  after three seconds it checks for state 3 before calling action 4.
  The separate inactivity check at `0x31D2E` can enter action 4
  directly or set the AUX standby flag at `0x20000189`. The latter
  can leave the power byte at 3. Wake at `0x39EE4` handles that flag
  separately and calls action 5 only from state 4.
* **Power-off.** Group 2 `0x4D` value 1 and the battery timeout post
  internal key `0x23` (a different table from LUCI job numbers).
  The path at `0x2760C` writes state 1, clears reset mode, sets bit 7
  of the power flag and saves settings. `0x3C454` requests LUCI shutdown
  and waits 1,000 ms before action 0. App restart at `0x3A3E4` performs
  the shutdown and immediately follows action 0 with action 1.
* **Sleep entry.** The [battery standby check](HARDWARE.md#power-actions-on-v44)
  uses a shared 900,000 ms inactivity clock. Once off, `0x32B5C` tests
  for more than 10,000 ms in state 1 on battery without touch, or the
  startup sleep request in state 1. It clears the request, writes state
  0, waits 100 ms, lowers PA02, puts pins into their sleep configuration
  (`0x35548(1)`), waits 100 ms, stops SysTick and changes the clocks.
* **Interrupt handling.** `0x3D194` programs RTC compare with 10,000
  **counts**. The loop clears the sleep marker, services the watchdog
  and executes `WFI` with SLEEPDEEP clear. RTC handler `0x3CBC4` writes
  marker 2, which repeats the loop. EIC handler `0x3CA04` clears the
  PB22 / PA23 flags without setting marker 2, allowing normal wake.
  RTC counts have not been calibrated against wall time.
* **Wake from sleep.** `0x32BF0` disables the RTC compare interrupt,
  restores clocks and SysTick, waits 100 ms and calls `0x35548(0)`
  for GPIO, UARTs, ADC and receive rings. After `Sleep out` it raises
  PA02, rebuilds runtime and panel state, sets state 1 and clears the
  service queue and scheduler. Starting audio still requires the power-on
  decision. STM32 likewise returns to state 1 at `0x08011AA0`.

## Reproduce locally

With both private V44 images in `fw/host-images/`, run from the repo root

```sh
python3 tools/a100_boot.py
python3 tools/a100_timers.py
pytest -q tests/test_a100_boot.py tests/test_a100_timers.py
```

The [boot decoder](../tools/a100_boot.py) checks both image hashes and
timer tables, then reads vectors, board initialization calls, power
cases, direct callers, delay arguments, ready jobs and timer IDs.
It scans Thumb halfwords for direct calls to known targets. The nine
power call sites per build were checked in disassembly. Indirect calls,
electrical effects and elapsed wall time cannot be inferred by that
scan alone. The tests use synthetic examples and skip private image
comparisons when the files are absent.
