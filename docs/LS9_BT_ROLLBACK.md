# A100 Bluetooth configuration recovery on LS9 p3957

**Hold the persistent trial.** The stock value on the test A100 is
`BT_CONTROLLER=3` (LibreEnv ID `0x44`). The proposed test value is 0.
A reboot retains a changed value. The read-only checks below work today.
USB readback previously worked without IP but needs the LS9 setting
service. Writing the restore value, booting with it and recovering with
that service down have yet to be demonstrated.

## Local recovery without LUCI

**A local settings reader works on p3957. An independent way to launch
it after a failed boot is still missing.** The current reader has no write
operation. Leave the persistent trial on hold.

| What failed | What can still work | Remaining dependency |
|---|---|---|
| Network access to SSH and LUCI | V44 service USB previously read the setting over UART. Its `libre set` command can send a write the same way (emulated only) | Running LS9 LUCI service |
| LUCI process or shared handler | A process already running on Linux can query `libre.EnvItems` locally | Binder, `servicemanager`, `LibreEnv` and a way to run the process |
| Linux startup, Binder or `LibreEnv` | No verified closed-speaker restore | Independent service environment for this A100 revision |

### What the live test proved

On 2027-01-01 the hashes of `startup.sh`, `firstboot`, `LibreEnv` and
`libenvitems.so` on the A100 matched the extracted p3957 copies.
`/system/bin/startup.sh` starts the Binder service manager, waits one
second, launches `LibreEnv` and the Wi-Fi loader, waits three seconds,
then launches LUCI. It starts `MessageBoxHandler` after another two
seconds. Process start ticks on the same live boot were 2006, 2109,
2410 and 2611 respectively. This confirms launch order only. A future
recovery process must wait for actual service readiness.

The [static ARM diagnostic](../tools/ssclient/bt_env_check.c) ran four
times from tmpfs. All four runs read ASCII 3 by both name and ID. Three
runs used an empty environment and input from `/dev/null`. SSH launched the program.
The program itself uses only the local Binder service for these reads.
SSH and LUCI stayed online. No outage or reboot was induced. Both normal
control paths subsequently reported volume 19, the four processes kept
their start ticks, PCM was closed and the temporary files were removed.

To reproduce the build from the repository root with Docker and ARMv7
emulation, use a temporary output directory on the development machine.

```sh
OUT=$(mktemp -d)
docker run --rm --platform linux/arm/v7 -v "$PWD/tools/ssclient:/src:ro" \
  -v "$OUT:/out" -w /src alpine:3.25 sh -ec '
  apk add --no-cache build-base linux-headers >/dev/null
  gcc -static -O2 -Iinclude bt_env_check.c binder.c -o /out/check'
```

Only run this on a verified p3957 image. With no arguments the reader
checks once with a five-second alarm. It opens no network sockets.
Exit 0 means all reads returned 3. Exit 10 means all returned 0.
Treat any other result, including termination by signal, as unknown.
These results do not identify the speaker or establish that a previous
change reached persistent storage.

### Boot watchdog rehearsal

**No automatic rollback runs on the stock speaker.** The live hashes of
`/init`, `/init.rc`, `startup.sh`, the watchdog binary, its setup script
and configuration template matched the extracted p3957 files.

* Boot explicitly starts `startup_ls6`. The separate `watchdog` service
  is disabled and marked `oneshot`. Neither the boot actions nor
  `startup.sh` start it. The live speaker had no running watchdog or
  generated `/data/watchdog/watchdog.conf`.
* `watchdog_setup.sh` regenerates that file from `/etc/watchdog.conf.in`
  and builds a PID list. A missing process can deliberately trigger a
  reboot. The template names a missing `/bin/health_check` and has no
  active repair command. A reboot alone retains the changed setting.
  We left the setup script, daemon and hardware watchdog untouched.
* The [p3957 init replay](../tests/test_ls9_bt_lifecycle.py) used a
  synthetic service record. A class start skipped it. An explicit start
  reached the expected executable and arguments at the `execve` boundary.
  We also simulated duplicate requests, a missing service or executable,
  and fork failure. OS calls were stubbed. Stock firmware contains no
  such reader service.

The read-only `--boot-check` option tries up to 15 times, one second
apart, while waiting for the local Binder service. Once the name and ID
agree, it waits one second and repeats both reads on a fresh connection.
A bad reply, disagreement or loss of the service ends the check immediately.
One 20-second alarm covers the whole run. These are rehearsal limits,
not measured cold-boot timings. No result causes a write or reboot.

The [synthetic tests](../tests/ls9_bt_boot.c) passed on the host and
emulated ARMv7. Without Binder the ARM reader exhausted its retries and
exited 1. In a separate host test, a simulated stalled Binder open
terminated on the real alarm after 20.1 seconds. On the running A100,
SSH launched the reader from tmpfs with an empty environment and input
from `/dev/null`. Both rounds returned 3. V44 USB also read the saved
identity and mode 3 twice. USB still depends on the internal LUCI
service. Neither live test exercised an outage.

### Where the boot decision belongs

**The process responsible for launching MessageBoxHandler needs to
act on the result.** A parallel reader can measure readiness, but
starting it earlier does not guarantee completion before the handler.
The [p3957 replays](../tests/test_ls9_bt_lifecycle.py) ran the actual
command dispatcher at `0x3b54` against two-command lists with synthetic
time, filesystem and process results. The next start was intercepted.

| Candidate | Observed behavior |
|---|---|
| Wait for a marker | `wait` at `0x312e` polls existence every 10 ms. An existing file passed immediately. A file appearing at 1,234 ms passed at 1,240 ms. The deadline uses whole monotonic seconds. Starting 990 ms into a second gave a timeout at 4,010 ms, before a marker due at 5,000 ms. Dispatch continued after timeout. |
| Run a check synchronously | `exec` at `0x246c` waited for the child. After exit 0, 1, 10 or termination by SIGALRM, the dispatcher logged the result and advanced to the next command in every case. |
| Trust boot completion | `init_modules.sh` sleeps five times and appends to `/data/wifi/up`. This file already contained 10 bytes on the running A100. `boot_complete.sh` independently writes its own marker after two seconds. Neither proves fresh settings or control health. |

The scripts and `init` matched the live hashes. On the observed boot,
LibreEnv and MessageBoxHandler started 502 ticks apart, consistent with
the five seconds of sleeps in `startup.sh`. This is a process launch
interval. It gives no lower bound on usable time after Binder publication.
The reader's 20-second limit exceeds that interval.

In the stock startup sequence through MessageBoxHandler, that handler
was the first program found to link `libbluetooth.so`. This search cannot
exclude dynamic loads. Replaying `initialize` from `0x110b4` with synthetic
settings showed that `BtENVCheck` reads `0x44` at `0x1181c`. Mode 0
exited early. With mode 3 the code read the same item again at `0x111f0`
before selecting the driver. The replay stopped before driver execution.
Do not change the setting during handler initialization.

### Startup supervisor rehearsal

The [read-only supervisor](../tools/ssclient/bt_env_check.c) and
[shell rehearsal](../tools/ssclient/bt_startup_rehearsal.sh) model the
decision before the shared handler starts. The shell prints service
milestones only. It never runs the vendor startup script, starts a
service, writes the setting or authorizes an experimental receiver.

The candidate for a controlled test image is a **foreground decision
in the launcher that owns the handler**. The matched p3957
`startup.sh` starts LibreEnv and the Wi-Fi loader, waits three seconds,
then launches Yani and LUCI. Its next two-second sleep precedes
mediaserver, LSDeviceService and MessageBoxHandler. The rehearsal
models that sleep inside the supervisor. Launch order places the check
after the LUCI launch request, but the supervisor never contacts LUCI.
No independent way to install or invoke it there on stock firmware has
been verified. A copy in tmpfs disappears at reboot.

The p3957 `ash` shell lost a completed background job's status across
a foreground sleep. A synthetic exit 10 returned 10 on immediate wait,
127 after a one-second sleep and 10 in the foreground. This reproduced
both under ARM emulation and on the A100. The minimal live PATH also
lacked the `[` command. The rehearsal uses a foreground call, `case`
and `test`. It must be invoked by absolute path beside the static binary
named `check`, built above.

`--supervise` forks a single reader. Only initial service unavailability
is retried, up to ten times at 100 ms intervals. It requires two fresh
name and ID pairs one second apart. The parent uses a monotonic clock,
holds a completed result until 2,000 ms and rejects results at or after
2,500 ms. It can stop only its own unreaped child. The timings are
rehearsal choices. Scheduler delay can extend the return time.

| Result | Meaning |
|---|---|
| 0 | Both rounds read stock mode 3 |
| 10 | Both read mode 0, restoration still required |
| 124 | Deadline expired |
| Other or missing | Unknown, including a failed or crashed checker |

On the running A100, SSH launched three rehearsals from private tmpfs.
Each reported `probe_ms=1007` and `elapsed_ms=2000`. Including the first
three-second delay, the modeled interval was 5.03–5.04 s. The actual
handler was already running. A separate fake Binder build on the same
unit handled delayed registration, mode 0, inconsistent reads, unexpected
exit and a hung reader. The hang returned 124 at 2,506 ms. All four
service start ticks, volume 19, mode 3 and the boot script hashes were
unchanged. The temporary directory was removed.

Run `pytest -q tests/test_ls9_bt_lifecycle.py` for the native tests.
With a C compiler they exercise the real supervisor against simulated
Binder calls. The firmware replays additionally need Unicorn and the
local extracted image. A future cold-boot test must independently
record actual service start times, prove that launch waits for the
decision, and check shared control health on failure. Keep the
persistent trial on hold until independent recovery is demonstrated.

### What survives a launcher failure

**Keep the decision in the foreground of the launcher that starts
MessageBoxHandler.** A controlled test image could use local Binder
there even if LUCI failed to launch and SSH never started. Finish
verification or handle failure before returning to init.

* **Live observation.** The post-reset baseline matched twice. The hashes
  of `/init`, `/init.rc`, `/system/bin/ash`, `LibreEnv` and `startup.sh`
  matched the extracted image. Root was read-only SquashFS and `/tmp` was tmpfs.
  The launcher reported `stopped`. The service manager, LibreEnv, LUCI,
  MessageBoxHandler and AirPlay shared a process group with parent PID 1.
  The SSH daemon started later in a separate group.
* **Firmware replay.** The normal init queue requests `startup_ls6`
  once and never explicitly starts `sshd`. The child reached `execve`
  with `/bin/sh /system/bin/startup.sh`. With synthetic wait statuses
  for exit 0, 10, 127 and SIGKILL, the child-exit handler at `0x6af8`
  cleared the PID and changed flags from `0x86` to `0x83` (disabled,
  one-shot). It reported `stopped` without requesting a group kill or
  restart. Repeating the entire script risks duplicating earlier services.
* **Readiness.** LibreEnv startup at `0x2b50` still attempted to register
  `libre.EnvItems` and start the Binder pool when either initialization
  stage returned an error. Both getters (`0x4a20` and `0x4a4a`) failed
  with the ready flag clear, even with synthetic mode 3 in memory.
  A registration error also reached pool startup. Require actual reads.
* **Simulated LUCI outage.** With LUCI absent and no SSH launch, normal
  restoration and a lost reply both resumed startup after verification.
  An ignored write held the launcher. These tests cover launch requests,
  leaving subsequent service health unverified.

The extracted p3957 shell returned success for a zero-byte executable.
The [shell rehearsal](../tools/ssclient/bt_startup_rehearsal.sh) now
requires exit 0 and a single stock report in the expected timing window.
The reader closes its copy of stdout so it cannot hold the shell's report
pipe open after a timeout.

On the running A100, missing and empty checkers both returned 1. A
simulated hang returned 124 after 2,506 ms and simulated mode 0 returned
10. The real local reader verified mode 3 in 1,006–1,007 ms and returned after
2,000 ms. The same boot, handler and HCI worker count remained afterward.
SSH launched these checks in private tmpfs. The temporary files were
removed. No service was stopped, setting changed or boot attempted.

The [stock launch paths](HARDWARE.md#starting-a-custom-program-at-boot)
still provide no verified way to insert this check at boot. First prove
unattended startup with mode 3 unchanged on a recoverable test image.
Record the decision and handler timing locally. A missing checker must
not strand an ordinary stock boot. During an armed trial, an unknown
mode must block Bluetooth startup.

### Offline LS9 boot replay

The [replay](../tests/ls9_boot_replay.py) covers the ordinary p3957
userspace launch sequence. It reads private firmware files locally.
To print the timeline and run the [handoff tests](../tests/test_ls9_bt_lifecycle.py)
with Unicorn and a C compiler available, run this from the repository root.

```sh
python -m pytest -q -s tests/test_ls9_bt_lifecycle.py -k 'ls9_boot or init_check_startup'
```

* The saved A and B boot headers and `83_IMAGE_NETWORK` specify
  `/dev/mtdblock9` and `init=/sbin/init`. All 53 initrd entries matched by
  name and payload, ignoring archive metadata. The archive has `init.sh`
  but no top-level `init`. The SquashFS symlink resolves to `/init`.
  The bootloader and kernel were not executed. The test does not infer
  which slot was selected.
* Unicorn enters the matched Thumb image on the ordinary branch at
  `0x3e12`. Its parser consumes the complete `init.rc`, registers 41
  services and queues 12 actions. The dispatcher at `0x3b54` visits all
  100 command records in order. Command effects are intercepted. A
  separate replay of `check_startup` at `0x42f4` reaches `exit(1)` if
  either the property or signal descriptor is invalid, before the
  supervisor could run.
* The clock models explicit sleeps and waits in the matched scripts.
  The model assumes existing settings, ready peripherals unless marked
  missing, and zero scheduling and I/O cost. It records launch requests,
  including binaries absent from this extraction. It never runs the
  vendor scripts, mounts storage or starts actual services.

| Model time from early-init | Normal path with fresh markers |
|---|---|
| 0–3 s | Device setup, filesystem mounts and the firstboot request |
| 3–9 s | Post-fs, property and signal setup, module initialization and Wi-Fi marker wait |
| 9–15 s | Copy helper, six-second sleep and AMP setup |
| 15–17 s | Service manager, LibreEnv and Wi-Fi loader. The separate boot-complete script writes its marker at 17 s |
| 19 s | LUCI launch request and the foreground supervisor in the trial model |
| 21 s nominal | Only a verified stock result allows the simulated media services and shared handler to proceed |
| 22–24 s | Remaining launch requests through AirPlay and Alexa |

With stale Wi-Fi markers the stock handler request moved to 16 s.
An unavailable crypto device with fresh markers moved it to 26 s.
These are simulated times. On both healthy test paths the real C
supervisor finished before the handler callback. The callback entered
the handler at `0x10fb6`, stubbed listener setup and stopped at its
Bluetooth singleton call. The matching library replay continued from
`instance()` through both mode reads and stopped before the driver.

Without a pending restore, mode 0, inconsistent reads, an unpublished service,
a terminated reader and a hang each held the modeled launcher. The independent completion
marker appeared in every case. A separate offline ARMv7 run with the
matching LS9 shell, synthetic Binder and printed service milestones
also preserved the order for immediate and delayed success, and held
on mode 0, changed mode and timeout.

**Holding the launcher also withholds shared controls and later players.**
The hold exists only in the offline test. An actual trial still needs
an independently verified way to return to stock and a test of
cold-boot readiness and control health.

### Automatic restoration in the emulator

The [boot replay](../tests/ls9_boot_replay.py) accepts a single pending
trial with a saved stock `BT_CONTROLLER` value of `3`. The real C
supervisor remains read-only. Its synthetic Binder requests use the same
in-memory setting as the emulated firmware getter and setter.

1. If the supervisor verifies stock mode, continue without writing.
   Only a stable disabled result (10) can trigger a restore.
2. Consume the attempt before any further I/O. Read the setting again by
   name and ID `0x44`. Both must still say `0` before writing `3` once.
3. Check both the dispatch and store results. An explicit error holds
   startup. After success or a missing reply, run the supervisor again.
   Both pairs of reads, one second apart, must report `3` to resume.

Run the restore cases with the same prerequisites as the boot replay.
The policy tests also run without private firmware.

```sh
python -m pytest -q -s tests/test_ls9_bt_lifecycle.py -k restore
```

The native and ARMv7 supervisor builds passed all eight scenarios. A
successful write and a write with a lost reply both resumed startup
at about 23 s with fresh markers. Verification added about two seconds,
excluding setter latency. Every launch request from `mediaserver` onward
kept its stock order and spacing. A lost request, ignored write, changed
value, conflicting reads, read timeout or store error held startup.

On a second simulated boot with the same trial, retained mode `3` started
normally. Reversion to `0` held startup without another write. The trial
state and setting exist only in memory. This does not establish flash
durability, unattended recovery on the A100 or physical radio readiness.

Two simulated faults differ from the real `LibreEnv` store (below). Its
setter has no path that acknowledges a write and keeps the old value, and
its only positive result means the value was already set. The real failure
is the opposite: a failed flash write is acknowledged and reads back as `3`
until the next boot. The replay covers that only as a reversion on the
second boot, which then holds startup.

### Firmware evidence and remaining work

* The [offline replay](../tests/test_ls9_bt_lifecycle.py) runs the actual
  `BnEnvItems::onTransact` at `0x4c3c` with fake parcels and a synthetic
  store. Calls 1 and 2 read a name or integer ID. Success produces an
  integer zero and a C string. The diagnostic only queries
  `BT_CONTROLLER` and ID `0x44`. It avoids the stock test client's callback
  registration and cleanup.
* The synthetic restore test reaches the separate setter dispatch at
  `0x4cf0` and stops at a fake store. A positive nonzero store result
  appears in the reply even though dispatch returns zero. The p3957
  client at `0x5180–0x5194` returns the transaction result without reading
  that integer. Never infer a successful restore from the caller's exit
  alone. Verify the mode again immediately and after a confirmed reboot.
  No live setter is included.
* The real store in `LibreEnv` (`0x3748`) returns 1 only when the value is
  unchanged and -1 for invalid input. Otherwise it replaces its RAM copy
  (`0x3852–0x386a`), appends a record to flash (`0x38b8`), ignores that
  result and returns 0. Getters read the RAM copy. In replay, a failed flash
  write therefore returned success and read back as `3`. Only a read after
  reboot, or a direct read of `cenv`/`senv`, shows what reached flash.
  Each changed value uses one of 63 record slots of 2 KiB. A full sector
  is compacted into the other partition.
* `firstboot` at `0x1810` checks the firmware status word at offset
  `0x18`. The saved `fw_stat` selects ordinary startup. In replay, the
  post-update branch alone requested firmware copying and status updates.
  No Bluetooth fallback was observed in this decision. The separate
  `boot_complete.sh` writes its marker after a two-second sleep without
  checking the control services. It cannot certify a healthy trial.
* The [V44 factory reset](A100_BOOT.md#recovery-paths) sends a LUCI
  request `0x96`. `MessageBoxHandler` handles it at `0x12f16` and calls
  `SetEnvToDefault`, which deletes `/data/*` and erases both `cenv` and
  `senv` (`LibreEnv` `0x365c`). That would return this item to its factory
  value 3 along with every other setting, but it needs the running handler
  and `LibreEnv`. The rear button risks losing setup and pairing. A power
  cycle retains the stored mode. Neither is a reliable single-setting restore.

The next proof needed is an [independent startup path](HARDWARE.md#starting-a-custom-program-at-boot).
On suitable test hardware, first demonstrate an unattended read-only
check on a fresh boot with network controls unavailable. A future
one-trial guard would need to run before Bluetooth startup, default back
to the original mode on a failed or unconfirmed trial, verify the result
and bound reboot attempts. A process launched from tmpfs cannot survive
that boot. Even such a guard would depend on Linux and the settings
service. It would not cover a damaged system image.

## Rehearse without changing the speaker

From the repository root, set `HOST` and `NAME` to the intended A100's
address and exact Studioart name. Use a new private file under the
ignored `fw/` directory on the development machine for the initial save.

```sh
BASE=fw/ls9-bt-stock-20261231.json
python3 -m tools.ls9_bt_rollback "$HOST" --name "$NAME" --save "$BASE"
```

Keep the original file. Repeat these two checks before any trial and
again after recovery.

```sh
python3 -m tools.ls9_bt_rollback "$HOST" --name "$NAME" --check "$BASE"
python3 -m tools.ls9_control_check "$HOST" --require-stock
```

The [reader](../tools/ls9_bt_rollback.py) opens two fresh LUCI connections,
waits for each subscription acknowledgement and requires matching named
replies with valid checksums. It stores a device UUID digest, firmware,
mode and schema locally with owner-only permissions. It refuses to overwrite
a baseline or save a disabled device as stock. Keep the digest private.
This identity comparison helps catch a wrong target. Verify the unit
physically. The pinned SSH host key ships in the firmware and does not
identify one unit.

| Reader exit | Meaning and next step |
|---|---|
| 0 | Both reads match the original mode. Skip writes. Verify running services separately. |
| 10 | Both reads report 0 on the expected unit. Restore target is 3. Stop for the approved recovery procedure. |
| Any other result | Stop. Check address, identity, firmware, transport and baseline. Never infer a value from a timeout. |

[Control check](../tools/ls9_control_check.py) uses temporary SSH and
probes LUCI and the controller tunnel. Stock mode requires one HCI worker
and a connected BLE control peer. These are service checks. Confirm audio
and the existing phone bond separately after a real restore.

If the check reports a subscription but no valid `0x40` reply, close
other local LUCI subscribers or run the check from a separate client IP.
The [p3957 reply selection](PROTOCOL.md#volume-replies-with-multiple-connections)
can send the volume answer to another connection from the same host.
The check still fails until it receives a valid reply itself. There is
no reason to reset the speaker to resolve a duplicate subscription.

## Verify the three boots

The verifier only observes. It cannot change a setting, reboot the
speaker or recover a failed boot. Run the stock rehearsal now with the
unit idle and the original private baseline. Choose a **new** local
directory for each trial, including a fresh one before any approved test.

```sh
HISTORY=fw/ls9-bt-trial-01
python3 -m tools.ls9_bt_rollback "$HOST" --name "$NAME" --check "$BASE" --history "$HISTORY" --stage stock
```

In a future approved trial only, use the same command with the stage
corresponding to the boot being observed. Take these observations
before opening the radio. Keep the [write preconditions](#preconditions-for-any-future-write)
and [restore procedure](#restore-procedure-for-a-future-approved-trial)
in effect throughout.

| Stage | Stored mode | Required running state | Duration |
|---|---|---|---|
| `stock` | 3 | One stock HCI worker, one stable local BLE peer | Three samples ten seconds apart |
| `disabled` | 0 | New boot, zero stock HCI workers, one stable local BLE peer | 91 samples over at least 15 minutes |
| `restored` | 3 | Third distinct boot, stock worker and stable local BLE peer back | 91 samples over at least 15 minutes |

The local BLE peer is expected in every stage. Stock code connects it
before reading the mode
([details](LS9_SOURCES.md#keeping-shared-controls-available)).

Each stage checks the speaker identity, firmware and mode twice before
and twice after monitoring. Each sample checks the shared handler, LUCI,
listeners, volume and controller playback. The monitor stops at the first
failure. Missing LUCI anonymous memory, a reading of at least 4,096 KiB
or growth of at least 1,024 KiB from the first sample also stops a stage.
These are conservative trial limits based on healthy readings near
1,000 KiB and the previous [restart failure](LS9_SOURCES.md#instrumented-restart-and-ble-control-channel-2026-12-31)
at 6,948 KiB. Review smaller sustained increases manually.

With `--stage`, exit 0 means the observed stage passed, including
expected mode 0 for `disabled`. Only plain `--check` uses exit 10.
Successful stages create private records linked by baseline and boot
digests. Keep the records together. They cannot establish that the phone
bond or audio works, or that a reboot occurred immediately after a write.
Use the separate pre-reboot digest in the restore procedure for that check.

**If a stage fails**, stop the experiment. Keep the speaker powered and
use plain `--check` to establish the current mode if available. A missing
`disabled` record prevents automated verification of the full sequence.
It must never delay recovery. Follow the approved restore procedure,
including the standalone post-boot monitor, even without that record.
Do not repeat a change to fill a gap in the history.

### Read-only rehearsal on 2027-01-01

Both local manifests passed (13 files). The live factory file matched
the private copy. Its CRC32 verified and item `0x44` contained ASCII 3.
The stock stage passed with both control paths reporting volume 19.
The verifier rejected the unchanged boot for the disabled stage.
The post-check still reported mode 3, with the original handler and
LUCI processes. No USB, pairing, reboot or configuration change was
used. The disabled and restored stages ran only against
[simulated responses](../tests/test_ls9_bt_rollback.py).

## Check CPU load after SSH recovery

On the post-reset p3957 boot, three shells from previous compound SSH
startup checks remained active under `TelnetServer` after the console
connections closed. Both cores had zero idle ticks with PCM closed.
Only the three known helper processes were terminated after verifying
their start times, parents, command markers and lack of an active
console. The stock services and SSH stayed up. Idle time returned to
794 of 798 ticks over four seconds. [Bluetooth replay times](LS9_SOURCES.md#sustained-sbc-replay)
roughly halved.

Keep the console step to the single service start. Run further checks
through SSH. Before timing a player, compare the first line of
`/proc/stat` twice, several seconds apart, with the speaker idle.
If idle ticks do not advance, identify the competing workload before
interpreting timings. Never stop shells by name or restart the shared
handler to clear load.

## Recovery from the rear service USB

**Leave the recessed button alone.** On the V44 test unit, a
[single brief press](HARDWARE.md#a100-rear-button) led to Wi-Fi setup,
lost KleerNet pairing and a changed LS9 UUID. No LS9 USB boot device
was observed. A changed UUID invalidates the old rollback fingerprint.

Tested on the A100 V44 with LS9 p3957 on 2026-12-31. Use the Mac with
the original private baseline, one connected A100 and no other serial
reader. The [USB check](../tools/ls9_usb_recovery.py) makes no network
requests. Leave the speaker powered normally. Run the stages separately.

```sh
python3 -m tools.ls9_usb_recovery
python3 -m tools.ls9_usb_recovery --controller
python3 -m tools.ls9_usb_recovery --check "$BASE" --name "$NAME"
```

| Result | What it establishes | Decision |
|---|---|---|
| One REVOXA100 FTDI adapter | macOS sees the controller's service connection | Check V44. Inventory alone never opens the port. |
| V44 responds | The controller runs its local shell. Its displayed LS9 information can be cached. | Try USB readback. |
| Two identical checked reads | The internal UART and LUCI setting service answered. Neither SSH nor TCP port 7777 is required by this test. | Use the same exit codes as the network reader. This tool cannot restore a value. |
| V44 responds but readback fails | The LS9 state remains unknown. A timeout alone cannot identify the failed component. | Stop. Do not write, restart the shared handler or treat a controller response as proof of LS9 health. |
| Marvell USB candidate | A device with the comparison platform's USB ID is present. Its identity and boot capability are unverified. | The tool refuses serial operations. Do not transfer images. |

The local check sends only `help` and `getvalue`. The latter reports
version 44 from local state in the [offline V44 replay](../tests/test_ls9_usb_recovery.py)
with the console formatter stubbed and no LS9 traffic. No raw output is
printed or saved. The second stage uses the V44 `libre get` handler at
`0x2C1C4`. Its four queries reach the serializer at `0x37A70` as type 1,
ID 208, with named `READ_` payloads. The replies must be type 2, status
zero, with valid CRCs. The live speaker returned the expected name,
device identity, firmware and mode 3 twice. The network services were
left running throughout.

The default serial output echoed the queries without the replies.
`--check` temporarily enables the controller's UART log mirror. Replay
showed `openlog` and `closelog` setting and clearing RAM byte
`0x20001BD8`. The tool checks for pre-existing logging, closes its
mirror on errors and verifies normal output afterwards. Keep the cable
connected until it finishes. If interrupted by cable loss or a killed
process, the mirror may stay on. Keep output private and confirm the
logging state before another attempt. The tool has no NV write, reset
or firmware upload command.

The same V44 handler accepts `libre set 208 WRITE_BT_CONTROLLER,3`. In
emulation it reached the serializer as type 2, ID 208. This would be a
restore route without the network. It still needs `luci_service` and
`LibreEnv`, has never been sent to a speaker and is not part of the tool.

**If the LUCI process itself is down**, the readback path is unavailable.
An offline replay of the V44 `libre reset` branch at `0x2C324` cleared PB07,
requested a 500 ms delay and set PB07 again with no LS9 traffic. This
uses the pin also seen in the [controller recovery sequence](A100_BOOT.md#recovery-paths).
The board connection and effect are unconfirmed. This branch was never
sent to the speaker. Even a successful reset would retain mode 0.
See the [independent boot checklist](LS9_USERSPACE.md#before-any-flash-trial).

## Passive USB enumeration

The [board investigation](HARDWARE.md#a100-usb-boot-evidence) separates
the controller's service port from the LS9's own USB bus. To watch
macOS for device changes without opening a port, run this from the
repository root. No speaker actions are required.

```sh
python3 -m tools.ls9_usb_recovery --watch 30
```

The watcher polls the macOS I/O Registry. It prints relevant baseline
devices and changes to USB identifiers and interface subclasses. Registry
IDs stay in memory. It does not print product strings or serial numbers.
Other USB devices connected during the run can also appear. Brief
connections between samples can be missed. Exit 0 means sampling completed.

On the running A100, the final 30-second test collected 52 snapshots.
The FTDI adapter was `0403:6001` with interface subclass `ff`. That
subclass alone cannot identify boot mode. Product ID `0d02` matches a
Linux startup setting. `1286:8174` is a comparison-device candidate.
Neither appeared. No boot transition was requested. Synthetic tests
covered arrival, late interface metadata, nested hubs and removal.
Even a new candidate would need independent identification before any
further test. The watcher stops at observation.

**Cable-only control.** The rear USB plug obstructs the recessed button
on the test A100. With power connected, unplugging USB removed the FTDI
device. A temporary ARM `ls9-player clock` process on the LS9 returned
all 121 one-second samples over SSH (longest interval 1.013 s). After
the cable was reseated the V44 console answered again. Uptime advanced,
the handler and LUCI PIDs were unchanged and both controls reported
volume 20. The player ran from RAM and exited without opening playback.
The host cannot see USB enumeration or early controller output while
the cable is out. See the [V44 reset branches](A100_BOOT.md#recovery-paths).

## Preconditions for any future write

1. Obtain approval for the specific change, rollback and reboots. Keep the
   phone disconnected. Leave pairing data alone. Stop if playback is active.
2. Prove a local LS9 recovery route on matching test hardware that can
   read and restore this one setting and reboot independently of LUCI,
   temporary SSH and the player. **Still missing.** The service USB reaches
   the V44 controller. SSH and LUCI share network and boot dependencies.
   Files or timers in RAM disappear at reboot. See the
   [recovery checklist](LS9_USERSPACE.md#before-any-flash-trial).
3. Confirm the baseline and both controls. Have the
   independent route available throughout. Avoid restarting the shared
   handler in isolation because of the
   [BLE control failure](LS9_SOURCES.md#instrumented-restart-and-ble-control-channel-2026-12-31).

## Restore procedure for a future approved trial

1. Stop the experimental receiver, release its HCI descriptor and keep
   automatic restarts off. Verify the original target with `--check`.
2. If the reader exits with 10 (stored value 0), the candidate
   network restore is one LUCI `0xD0` request with payload
   `WRITE_BT_CONTROLLER,3`. The general CLI guards this item with
   `--force`. Status 2 also answers a write of the value already stored.
   The rehearsal tool has no write operation. Never use a
   generic default, erase the environment or copy a partition to restore
   this item.
3. Treat a missing acknowledgement or client crash as an unknown outcome.
   Run `--check` again from scratch even on success. Never retry a write
   blindly. If the reads disagree, stay at 0, or fail, stop before a
   reboot and use the previously verified independent route. If LUCI is
   unreachable, use that route immediately.
4. Only after two reads report 3 (from `LibreEnv`'s RAM copy, so not yet
   proof of persistence), prepare for the approved reboot if the
   disabled configuration was applied. Immediately before reboot, record
   that boot's digest in a new private file on the development machine.
   Do this for each planned reboot, even if a prior boot was recorded.
   Stop if the check fails.

   ```sh
   BOOT=fw/ls9-before-restore.boot
   python3 -m tools.ls9_control_check "$HOST" --probe-controls --save-boot "$BOOT"
   ```

5. After the approved reboot, re-enable temporary SSH. Repeat `--check`
   for the same device, verify a different kernel boot and monitor
   stock services for at least 15 minutes. A different process ID alone
   cannot pass the boot check.

   ```sh
   python3 -m tools.ls9_control_check "$HOST" --after-boot "$BOOT" --require-stock --samples 91 --interval 10
   ```

6. Stop on another reboot, service replacement, missing control, OOM or
   sustained LUCI memory growth. Review the memory trend manually.
   Confirm the same phone reconnects without pairing again, then verify
   stereo playback, pause, volume and source changes.

## Evidence from 2026-12-31

The private backup's `lsync_FENV.bin` matched the speaker by SHA-256.
The factory body passed CRC32 and contained ASCII 3 at ID `0x44`.
A read-only check of all 64 slots each in `cenv` and `senv` found no
record for that ID. This is consistent with the unit using its factory
value. The setter compares only with the current value, so a restore
after a write of 0 appends an override record of 3 even though the
effective value matches. Byte-for-byte restoration has not been tested.

The [mock store](../tests/test_ls9_bt_rollback.py) saw a single restore
packet with a normal reply and with a dropped acknowledgement. Fresh
reads distinguished a lost reply after applying the change from a lost
request with the old mode still present. On the running A100 a temporary
record correctly rejected the unchanged boot. The different-boot case
was tested with simulated SSH observations.

The temporary ARM build refused stock mode before HCI access. All 33
simulated Bluetooth tests passed on the LS9 CPU. The stock baseline
passed 91 samples over 15 min 32 s on the same boot with the same handler
and LUCI process. One HCI worker and one BLE peer remained present.
Both control paths responded. LUCI anonymous memory ranged from 960 to
964 KiB. RSS was 2,888 KiB at both ends. Two fresh LUCI reads still
reported 3. No configuration write, reboot, service restart, radio claim
or pairing took place. This measures healthy stock operation only.

### Why the player stopped using getenv

A separate shell read printed 3 and then exited with SIGSEGV (139).
The LS9 stayed up. No retained dump or fault location was available.
Both `getenv` and `setenv` resolve to the same `testenv` binary. The
local p3957 copy matched the device by SHA-256
(`7b60e468f7e88858497a7e3ff03c5a16063c02b4116856c02ae6d3f2a732cefd`).

The Thumb disassembly shows a callback registration for the literal
name `ssid` at `0x2332` and the Binder thread pool starting at `0x2350`,
both before command selection. An `EnvHelper::getenvvalue` call at
`0x23fe` handles a read, with a successful
read printing the value at `0x246a`. The shared exit path logs
“testenv app closed successfully” at `0x242e` **before** conditional
`RefBase::decStrong` at `0x2440` and return at `0x245c`. Neither the
value nor that log line proves clean exit. The fault could be in logging,
cleanup, another thread or process shutdown. No evidence identifies
a specific instruction or establishes that the writer also crashes.

An [offline replay](../tests/test_ls9_testenv_replay.py) executed the
client's main function with stubbed library calls. Both success and
failure from each environment helper led to the same closing log and
exit code zero. Passing the full executable path as `argv[0]` skipped
the helper, printed a name error and also returned zero. The replay
doesn't exercise real Binder threads, destructors or persistent storage.

The [player](../ls9-player/src/bluetooth/controller.rs) now queries
loopback LUCI with a two-second budget. Only a checked, named
`BT_CONTROLLER:0` reply can pass the setting gate. The other runtime
guards still apply. There is no shell fallback. Avoid relying on
`setenv` as an independent recovery route.
