# A100 Linux software and recovery plan

Start with a temporary audio player on the stock Libre LS9. Keep the
Revox V44 controller in charge of power, battery, amplifier, DSP, keys and
Kleernet pairing. Keep the stock kernel, bootloaders, network services and
renderers while we test playback and handover. Replacing the whole Linux
userspace is a later option. **Independent A100 recovery is unproven.**

## First implementation

The [Rust player](../ls9-player/README.md) runs alongside the stock LS9
services. It can yield the output to AirPlay and leave the speaker usable
after an error. Its playback tests run on a development machine without
a speaker.

1. **Model playback on the desktop.** Separate the player state machine
   from the audio focus service and PCM output. Use synthetic callbacks
   to test grant, denial, pause, resume, volume, stop and handover.
   Never start output after a denied grant. On error or disconnect, close
   the output and release any claim. Repeated stop events must be harmless.
2. **Check the Linux build early.** Cross-compile a minimal ARMv7
   hard-float binary and check that it starts and exits from `/tmp` on
   build 3957. Log the binary size and runtime memory use. The observed
   environment has Linux `3.8.13-mrvl`, glibc 2.27 and a 32 MiB `/tmp`.
   Check runtime and library compatibility before choosing dependencies.
3. **Reuse the working audio path.** Use the C [ssclient](../tools/ssclient/README.md)
   as the reference for Binder callbacks and ALSA. Request source 31
   through `libre.sourceswitch`. After a grant, report playing with
   `UpdatePlayerState(0)` so V44 unmutes, then deliver 48 kHz stereo
   `S32_LE` PCM. Leave the controller UART to the stock `luci_service`.
   Test with a local clip before adding Sendspin networking.
4. **Verify coexistence.** On the development speaker, check touch
   controls, volume callbacks, partner playback, release on exit and
   AirPlay takeover. Test a process crash and confirm that stock playback
   can resume. Reboot and check that only the stock services start.
   Keep the second A100 on stock software as a reference.

**Status (2026-12-22).** Step 1 is done in [`ls9-player`](../ls9-player/README.md):
the state machine with desktop tests for grant, denial, pause, resume,
volume, stop, AirPlay takeover, output and focus errors, disconnects and
drops. The ARMv7 half of step 2 is built: a static, non-PIE musl binary
(EABI5, hard-float, about 360 KB) whose lints, tests, `selftest` and
`probe` pass under ARMv7 emulation, and on build 3957 from `/tmp`. For
step 3 the Binder transport and the ALSA output follow ssclient's C
sources, and a `tone` command repeats ssclient's tone run. A lost focus is
confirmed with `NotifyPlaybackStopped` instead of a release, as the C
client did. A scripted kernel and focus service test the whole Binder
exchange on a desktop. **On 2026-12-22 `tone` ran on the chief A100**: granted
in 9 ms, the volume callback arrived, 4 s of tone went to `hw:0,0` in the
expected format and was heard on both speakers, and the output was
reported stopped and released. In a 60 s run the touch Play/Pause key
paused and resumed it twice, and volume, next and previous callbacks
arrived. Starting AirPlay from a phone took the output over: the player
closed `hw:0,0` and confirmed with `NotifyPlaybackStopped` 2 ms after the
stop callback, and AirPlay was granted
([run log](../ls9-player/README.md#on-the-speaker)). After a `SIGKILL`
during playback, the kernel closed the PCM and `mediaserver` cleared the
focus on `binderDied`, and AirPlay then got the output at once. But
`mediaserver` told the controller nothing, so it kept source 31 as playing
until AirPlay claimed the output. `ls9-player supervise` now covers this.
It runs the player as a child, and when the child dies holding the output
it claims and releases once if ALSA confirms the PCM is closed. An
unreadable status skips the claim. On the speaker, the controller got `Play
Status` 1 and `Current Source` 0 about 260 ms after a `kill -9`. The player
also stops cleanly on SIGINT, SIGTERM and SIGHUP. The step 4 checks are
done. On 2026-12-23 the first local clip played: `play` streamed a 9 s
48 kHz WAV under `supervise`, and its left-only and right-only tones came
from the correct speakers of the Kleernet pair. Step 3's local clip test is
done. Also on 2026-12-23, `ls9-player sendspin` played Music Assistant's
stream: our own mDNS responder advertised the player, Music Assistant
connected over the encrypted Sendspin 1.0.0-rc2 session, and after the
operator's approval it streamed 24-bit PCM that the player scheduled by
server timestamps ([details](../ls9-player/README.md#sendspin)). It offers
native volume and mute through the speaker's own control port. Music
Assistant keeps it as a player of its own next to the speaker's AirPlay
player, because its AirPlay bridge holds that player's only Sendspin
output ([details](../ls9-player/README.md#music-assistant-shows-two-players)). It measures its network timing, reports the
lowest buffer that link needs (170 ms on Wi-Fi), restarts a seek with a
250 ms lead, and passes the speaker's own play controls to Music
Assistant's queue ([runs](../ls9-player/README.md#timing-and-controller-runs-2026-12-23)).

The [live C experiment](HARDWARE.md#sendspin-on-the-stock-ls9) already
played audio on both A100s, handled touch events and handed off to
AirPlay. The Rust player has repeated all of it and adds crash recovery
and a first Sendspin player. Defer startup changes, a local web API and MQTT until
the temporary player passes the coexistence tests.

The [controller emulator](CONTROLLER_REQUIREMENTS.md#verification-in-the-emulator)
runs stock V44 with simulated peripherals. It can supply reference
traces, but it does not boot Linux or test LS9 recovery.

Further sources, starting with AirPlay 2, and the modular structure they
need are planned in [Audio sources for the LS9 player](LS9_SOURCES.md).

## Deployment and failure handling

| Stage | What changes | How to recover | Evidence still needed |
|---|---|---|---|
| Temporary player | Manually launched process in RAM | Stop the player or reboot to remove it | Crash recovery verified on the A100. Check stock playback after reboot and paused handover on hardware |
| Persistent application | Two application versions and a separate supervisor on stock Linux | Start the last healthy version, or disable the player and leave stock services running | Storage budget, reliable startup, independent disable path and failure tests |
| Replacement userspace | Proposed custom root filesystem with the original kernel and V44 | Restore the unit's own known-good system independently of the installed userspace | Proven recovery, working controller link and explicit decisions about streaming compatibility |

Build 3957 has [no confirmed unconditional startup hook](HARDWARE.md#starting-a-custom-program-at-boot)
on writable storage. About 47 MiB was free on `/lsync` during the
investigation. Check actual space for both versions, configuration and
an interrupted update. The Cast process list depends on Cast being
enabled and can change during an update.

For application updates, stage and verify a candidate separately. Keep
the previous binary and compatible configuration. Record the trial
before launch so an interrupted boot cannot cause an endless retry.
Only promote a candidate after sustained local health checks for the
control interface, audio service and network management. Test failed
startup, hangs, lost connectivity and interrupted updates. Bound retries
and keep the player silent in recovery mode. A remote server outage alone
should not trigger rollback.

If replacing Libre services later, first reproduce the [LUCI handshake
and control tunnel](HARDWARE.md#ls9-to-controller-link) with V44. Verify
Studioart and Home Assistant compatibility on ports 50007 and 7777.
Reassess AirPlay, Cast and Spotify Connect individually before removing
their stock services. [Encore](HARDWARE.md#open-firmware-options) is a
design reference for another product with different peripherals and
flash layout. Never install an Invoke image on an A100.

## Backup inventory

Status for the chief A100 on 2026-12-31. All nine entries in
`fw/a100-mtd-20261219/SHA256SUMS` passed verification and matched fresh
device checksums. The live partition map also matched the saved map.
The second private set in `fw/a100-recovery-20261231/` contains the map,
three new data-area images and their SHA-256 manifest. Each image matched
its expected length, a second read of the read-only MTD node and the
saved file's checksum.

| Local evidence | Contents |
|---|---|
| Checksums verified | `mtd0–3` (block 0 and bootloaders), `mtd5–6` (trusted components), `mtd7` (boot image), `mtd11` ([BSL updater](HARDWARE.md#stock-update-path-bsl)) and a separate `lsync_FENV.bin` |
| New copies verified | `mtd8` bootimgs_B (10 MiB), `mtd9` rootfs (40 MiB), `mtd12` fw_stat (128 KiB) |
| Earlier files outside both manifests | `mtd4` (factory settings), `mtd13–15` (environment), read on 2026-08-04 |
| Missing live partition copies | `mtd10` app and `mtd16` localstorage, both mounted read-write as YAFFS2 |

All 13 manifest entries still verified on 2027-01-02. The copies of
`mtd3`, `mtd6`, `mtd13` and `mtd14` are entirely erased. The environment
copies predate the [factory reset of 2026-12-31](HARDWARE.md#a100-rear-button),
whose handler erases `cenv` and `senv`, so treat them as stale. A
`mtd10` copy read in August 2026 is no longer present.

Raw copies of the three YAFFS2 partitions omit the spare bytes, where
YAFFS2 normally keeps its tags on 2 KiB pages. Keep a file-level archive
of `/lsync`, `/system/chrome` and `/factory_setting` as well.

All 25,110,927 bytes of the SquashFS 4 filesystem matched the private
`83_IMAGE_NETWORK` at offset `0x8402C0`. The comparison excludes partition
padding. Offline extraction of `init.rc`, `testenv` and `luci_service`
also matched the p3957 firmware files.
The two boot images differ. The device reports 2,048-byte pages and
64-byte spare areas. The copies omit spare bytes, and bad-block and ECC
counters were unavailable. No NAND restore or alternate slot boot was tested.

The 256 MiB `mtd17` device overlaps the partitions. The partition map
shows two boot image slots and one 40 MiB root filesystem. There is no verified
automatic rootfs rollback. The [stock updater](HARDWARE.md#stock-update-path-bsl)
in `mtd11` only installs files staged beforehand. The [network update](HARDWARE.md#shared-firmware-container)
contains boot and rootfs regions and cannot restore a whole speaker.

The [coverage check](../tests/test_ls9_bt_lifecycle.py) compares both
declared p3957 update payloads against the saved partitions. The
`0x840200` bytes of `bootimgs` match the beginning of A. The remainder
of A contains 1,532 bytes other than erased fill. Their purpose is
unknown. B differs and has no separate region in this update. The
`0x17f3000` bytes of `rootfs` match the beginning of `mtd9` and the
remaining bytes there are all `0xff`. A fresh check through the A100's
read-only nodes matched the saved map and all four full data areas
(`mtd7`, `mtd8`, `mtd9`, `mtd12`). These checks establish backup
identity only. The updater's treatment of padding remains unknown.

## Diskless ARM boot and recovery rehearsal

The [QEMU test](../tests/ls9_ramboot.sh) builds two independent
initramfs archives for the ARM `virt` machine. They share an Alpine
ARMv7 kernel and static BusyBox. Neither archive contains speaker
firmware. **Do not install these images on an A100.**

The trial runs the [supervisor rehearsal](LS9_BT_ROLLBACK.md#startup-supervisor-rehearsal)
from PID 1 with synthetic Binder and no disk, SSH, LUCI or network.
The external test harness gives it one boot and a 12-second deadline.
Only the exact successful decision sequence and clean guest power-down
count as success. QEMU can return zero after a guest panic. The monitor
starts a separate guest on failure. Its minimal recovery image proves
that a separate PID 1 can start and power off without the trial files.
It performs no settings or firmware restore.

| Guest fault | Expected result |
|---|---|
| Stock mode 3 | Decision 0 and clean shutdown, no recovery |
| Disabled mode, stuck reader or missing checker | Decision 10, 124 or 1, then recovery |
| Missing init or panic after a success message | Recovery even if QEMU exits zero |
| Hang before or after a successful check | External timeout and recovery |

To reproduce, use a fresh staging directory and an empty output
directory. Build the guest files in an ephemeral ARM container.

```sh
STAGE=$(mktemp -d)
OUT=$(mktemp -d)
cp tests/ls9_ramboot.sh tools/ssclient/bt_startup_rehearsal.sh "$STAGE/"
docker run --rm --platform linux/arm/v7 -v "$STAGE:/out" \
  -v "$PWD/tools/ssclient:/src/tools/ssclient:ro" \
  -v "$PWD/tests/ls9_bt_boot.c:/src/tests/ls9_bt_boot.c:ro" alpine:3.25 sh -ec '
  apk add --no-cache --no-scripts linux-virt busybox-static build-base linux-headers
  cp /boot/vmlinuz-virt /out/vmlinuz
  cp /bin/busybox.static /out/busybox
  gcc -std=c11 -static -O2 -Wall -Wextra -Werror /src/tests/ls9_bt_boot.c -o /out/check'
```

Use an existing Linux image with QEMU system emulation for ARM,
BusyBox shell tools, cpio and gzip. The local run used QEMU 10.0.0,
Linux 7.3.11-0-virt and a Cortex-A15 virtual CPU.

```sh
docker run --rm --network none --read-only --tmpfs /tmp:size=48m \
  --cap-drop=ALL -v "$STAGE:/test:ro" -v "$OUT:/out" -w /test \
  --entrypoint /bin/sh owrt-qemu:latest /test/ls9_ramboot.sh
(cd "$OUT/qemu-virt" && shasum -a 256 -c SHA256SUMS)
```

The monitor runs **outside** the guest. The A100 has no demonstrated
equivalent that can select a known-good environment if Linux or PID 1
fails. Both stock slots reference the same root filesystem. Preserve
both slots and that filesystem. Before any hardware trial, demonstrate
an independent, supported RAM boot on matching hardware that can read
the original partitions with the installed userspace unavailable.

## Closed-speaker recovery checks

The [local settings reader](LS9_BT_ROLLBACK.md#local-recovery-without-luci)
verified the Bluetooth mode through Binder without a LUCI request. SSH
launched it on a healthy boot. The [boot watchdog rehearsal](LS9_BT_ROLLBACK.md#boot-watchdog-rehearsal)
found no automatic start for the stock watchdog. A fresh boot still
needs an independent launch mechanism, and a failure of Linux or
LibreEnv needs a separate recovery environment.

The [USB diagnostic](LS9_BT_ROLLBACK.md#recovery-from-the-rear-service-usb)
reaches V44 independently and reads settings over the internal LUCI UART.
On the running A100, Linux reported `ttyS0` as the active console, shared
with the host MCU. The console service was stopped, UART1 reported
`unknown`, and `adbd` was disabled in the matching `init.rc`. The LS9
was USB host to the Exar hub. No USB gadget controller or serial gadget
was visible. The Mac saw the Revox FTDI adapter only.

The [LS9 datasheet, pp. 14–15](https://fcc.report/FCC-ID/2ADBM-LS9-AC11DBT/3586795.pdf#page=14)
distinguishes the USB interface, debug UART and host UART. Board revision
and routing still need physical confirmation. A module specification
alone does not establish a usable port on this speaker. The next evidence
needed is a board photo or service schematic identifying the installed
module revision and any direct factory service connection.

## Before any flash trial

- [ ] Complete read-only backups for the exact development unit. Record
      board revision, build, partition map, sizes, NAND bad-block handling,
      read errors and checksums. Verify repeat reads where data is stable.
      Keep a separate offline copy. Keep images, credentials, certificates
      and identifiers private and specific to each unit.
- [ ] Identify the installed LS9 revision and its USB recovery interface.
      The external service USB is the controller's serial console. The
      [Libre guide](https://fcc.report/FCC-ID/2ADBM-LS9-AC11DBT/2974256.pdf#page=15)
      documents USB boot on an evaluation kit. The [live USB tree](HARDWARE.md#a100-usb-boot-evidence)
      confirms the internal hub. A direct factory USB connection and
      boot control on this assembly remain unverified.
- [ ] Confirm an independent recovery environment can start without the
      installed Linux system or network and read the expected partitions.
      USB enumeration alone only establishes device detection.
- [ ] Demonstrate and document a known-good restore on matching test
      hardware before a custom image trial. Verify a cold boot, device
      identity, networking, controller handshake, playback and pairing.
      A supervisor inside a broken root filesystem cannot do this job.

Keep the [controller recovery work](CONTROLLER_REQUIREMENTS.md#safety)
separate. Neither the LS9 backup nor the network update covers the
controller bootloader.
