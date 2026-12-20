# ssclient: test client for the LS9's audio focus

`ssclient` is a small static program for the Libre LS9 module in the
STUDIOART A100. It asks Libre's focus service for the audio output, the same
way AirPlay or Spotify does. It then reports playback so the controller
unmutes, can play a short test tone, logs the callbacks it gets, and hands the
output back. The results are in
[hardware notes: source handover](../../docs/HARDWARE.md#source-handover).

It needs none of the LS9's own libraries and changes nothing on the speaker.
Copy it to `/tmp`, which is cleared at the next reboot.

## Build

Docker with `linux/arm/v7` emulation (Docker Desktop has it):

```sh
tools/ssclient/build.sh
```

The result is `tools/ssclient/ssclient`, a static armv7 hard-float binary
(musl, about 290 KB).

## Run

Start SSH on the speaker first (see
[root shell](../../docs/HARDWARE.md#root-shell-on-the-ls9)), then copy and run:

```sh
ssh root@SPEAKER_IP 'cat > /tmp/ssclient && chmod 755 /tmp/ssclient' < tools/ssclient/ssclient
ssh root@SPEAKER_IP '/tmp/ssclient 31 12 tone'
```

`ssclient [source] [seconds] [mode]`:

| Argument | Meaning |
|---|---|
| `source` | Libre source number to claim. Default 31. Sources 1, 4, 14, 24, 27 and 28 get special handling in `mediaserver`. With 2 or 12 the controller sends `DMR Start` |
| `seconds` | How long to hold the output. Default 20 |
| `tone` | Report playing, play 4 s of 440 Hz at −30 dBFS on `hw:0,0`, report stopped |
| `hold` | Report playing for the whole time and mirror play/pause events back |

Running it takes the output from whatever is playing. The controller then
mutes or closes the old source. `mediaserver` logs each step under the tag
`SourceSwitch-Native` (`logcat -d -s SourceSwitch-Native`).

## How it talks to the speaker

- Binder service `libre.sourceswitch` in `mediaserver`, interface
  `libre.ISourceSwitch`. Transactions: 1 `PlayMySource(listener, source)`,
  2 `DisconnectMySource(listener)`, 3 `NotifyPlaybackStopped()`,
  4 `UpdatePlayerState(listener, state)`. Neither direction uses an
  interface token.
- Its own listener `libre.ISourceSwitchListener` receives 1 (stop),
  2 `OnPlayControlEvent(text)`, 3 `OnVolumeChangeEvent(text)` and 5 (two
  strings).
- Audio goes straight to ALSA `hw:0,0` (S32_LE, 48 kHz, stereo, 1024 × 4)
  through tinyalsa.

## Licences

| File | Origin | Licence |
|---|---|---|
| `ssclient.c`, `binder_proto.h`, `include/cutils/log.h`, `build.sh` | Written for this repository | MIT (repository licence) |
| `binder.c`, `binder.h` | AOSP `frameworks/base/cmds/servicemanager`, tag `android-4.0.4_r2.1`. Modified, see the note at the top of each file | Apache License 2.0, text in `third_party/LICENSE-Apache-2.0.txt` |
| `pcm.c`, `include/tinyalsa/asoundlib.h` | AOSP `external/tinyalsa`, tag `android-4.0.4_r2.1`. Unmodified | BSD 3-clause, text in each file's header |

`binder_proto.h` declares only the Binder protocol constants and structure
layouts the tool needs. It does not copy the kernel's GPL header.
