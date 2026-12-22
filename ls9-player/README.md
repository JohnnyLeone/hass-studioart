# ls9-player

First step towards a temporary audio player for the Libre LS9 module in the
Revox STUDIOART A100, following [the LS9 plan](../docs/LS9_USERSPACE.md#first-implementation).
Rust, standard library only.

So far it contains:

- the **player state machine** (`src/player.rs`), separate from the audio
  focus service and the PCM output, which plug in through the `Focus` and
  `Output` traits
- the parsers for the focus service's play control and volume callbacks
  (`src/control.rs`)
- the **Binder messages** for `libre.sourceswitch` (`src/binder.rs`): the
  service manager lookup, `PlayMySource`, `UpdatePlayerState`,
  `DisconnectMySource` and `NotifyPlaybackStopped`, and decoding of the
  listener's callbacks into player events. Byte layouts follow the 32-bit
  kernel ABI and ssclient's AOSP helpers, and are checked by tests
- in-memory backends for tests (`src/fake.rs`)
- a `probe` command that prints the kernel, architecture, binary size and
  memory use, for the first run on the speaker

There is **no Binder transport (`/dev/binder` ioctls) and no ALSA output
yet**. Nothing here talks to a speaker. The C [ssclient](../tools/ssclient/README.md) remains the
reference for both.

## Rules the state machine keeps

1. Ask for the output first (`PlayMySource`, source 31 by default). Never
   open the output after a denial.
2. Report playing (`UpdatePlayerState(0)`) before audio, so the V44
   controller unmutes.
3. On stop, an output error, a disconnect or when the player is dropped:
   close the output and release the claim (`DisconnectMySource`), each
   exactly once. When the service takes the output away (listener
   callback 1, for example AirPlay), close the output and confirm with
   `NotifyPlaybackStopped` instead, as ssclient does. Repeated stop events
   do nothing.
4. Record volume callbacks but keep writing full-scale audio. V44 applies
   the volume in the DSP.

## Desktop

```sh
cargo test
cargo run -- selftest
cargo run -- probe
```

## ARMv7 build for the LS9

```sh
./build-armv7.sh
```

It builds in an emulated `linux/arm/v7` Alpine container, runs the tests,
`selftest` and `probe` there, and copies the binary to `ls9-player-armv7`.
The binary is a static, non-PIE musl executable (ARMv7, EABI5,
hard-float, about 228 KB):

- static musl avoids the LS9's glibc 2.27 and its library set
- non-PIE: QEMU's user-mode emulation crashed the static-PIE test binary
  that Alpine builds by default
- Rust's standard library supports the LS9's Linux 3.8.13 kernel (minimum
  3.2)

The probe values from the container describe the emulator, not the
speaker.

## Next

1. Run `ls9-player-armv7 probe` and `selftest` from `/tmp` on build 3957
   and record the size and memory use (step 2 of the plan).
2. Add the Binder transport (`BINDER_WRITE_READ` with the messages from
   `src/binder.rs`) and the ALSA output behind the traits, then play a
   local clip (step 3).
