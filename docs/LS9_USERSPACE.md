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

Status for the chief A100 on 2026-12-22, based on the saved partition
map and private backup files. All nine entries in the private
`fw/a100-mtd-20261219/SHA256SUMS` manifest passed verification.
This checks file integrity only.

| Local evidence | Contents |
|---|---|
| Checksums verified | `mtd0–3` (block 0 and bootloaders), `mtd5–6` (trusted components), `mtd7` (boot image), `mtd11` (BSL) and a separate `lsync_FENV.bin` |
| Earlier files outside that manifest | `mtd4` (factory settings), `mtd13–15` (environment) |
| Missing live partition copies | `mtd8` bootimgs_B, `mtd9` rootfs, `mtd10` app, `mtd12` fw_stat and `mtd16` localstorage |

The 256 MiB `mtd17` device overlaps the partitions. The partition map
shows two boot image slots and one 40 MiB root filesystem. There is no verified
automatic rootfs rollback. The [network update](HARDWARE.md#shared-firmware-container)
contains boot and rootfs regions and cannot restore a whole speaker.

## Before any flash trial

- [ ] Complete read-only backups for the exact development unit. Record
      board revision, build, partition map, sizes, NAND bad-block handling,
      read errors and checksums. Verify repeat reads where data is stable.
      Keep a separate offline copy. Keep images, credentials, certificates
      and identifiers private and specific to each unit.
- [ ] Identify the installed LS9 revision and its USB recovery interface.
      The external service USB is the controller's serial console. The
      [Libre guide](https://fcc.report/FCC-ID/2ADBM-LS9-AC11DBT/2974256.pdf#page=15)
      documents USB boot on an evaluation kit. The A100's internal hub
      and access to the module still need verification.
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
