# The STUDIOART protocol (reverse-engineered)

This document is the developer/tinkerer reference for the Revox STUDIOART
network protocol as used by the [hass-studioart](../README.md) integration.
Everything below was verified against a packet capture of the StudioART app
controlling an A100 (firmware `LS9 V3957 / Controller V44`) unless marked
otherwise. "Verified on a live speaker" means the command was replayed against
real hardware and the effect confirmed.

The speaker exposes two TCP ports:

| Port | Purpose |
|---|---|
| 50007 | Control: binary request/response **and** ASCII commands, on the same socket |
| 7777 | Event/push channel: state pushes, command mirror, app-style ASCII ops |

## Port 50007 — control

Carries **two protocols at once**:

### 1. Binary request/response (status + settings)

Length-prefixed frames:

```
[uint16 length][uint16 group][uint8 cmd][payload...]
```

`length` counts everything after itself (`2 + 1 + len(payload)`). `group` is a
namespace (`2` = device/settings, `3` = multi-room/Kleernet). Settings follow
a triplet: **get = N, reply = N+1, set = N+2**; a set is acknowledged with the
same reply cmd `N+1` carrying the new value. Payloads are a single byte or a
UTF-8 JSON object.

| Group | Get | Reply | Set | Meaning | Payload / notes |
|---|---|---|---|---|---|
| 2 | — | — | `0x03` | **Select source** ✓ | Select `19` for Bluetooth or `25` for Analog IN. Display-only IDs are `1` for AirPlay, `4` for Spotify Connect and `31` for a URL stream started with `cmd url`. Group 3 `0x03` reads multi-room state. |
| 2 | `0x28`* | `0x29` | `0x2A` | **Volume** ✓ | 0-100; `0x29` is pushed on every change, and the speaker echoes a console frame (`group 0x00FF`, cmd `0xFF`) with `{"cmd":"set volume:NN OK"}` |
| 2 | `0x30` | `0x31` | — | Preset list | V44 combines [five slots](A100_SETTINGS.md#preset-storage) into a JSON array. Returned `[]` with all presets empty |
| 2 | `0x34` | `0x35` | `0x36` | **Loudness** ✓ | `0/1` — verified on a live speaker |
| 2 | `0x37` | `0x38` | — | **Device status** | JSON: `SSID, MAC, RSSI, IP, SN, LS9, Kleernet, Controler, Name, Battery, STBY, volume, Brightness, UpdateMode, UpdateState, mcuType, AutoPowerOn, PowerOnSrc, netstate`. `RSSI` is a quality code, higher = worse: `1` = Very good (−44 dBm or better), `2` = Good (−45 to −64), `3` = Bad (−65 to −79), `4` = Very bad (−80 or worse). Codes 2–4 seen on devices; thresholds from the [controller firmware](HARDWARE.md#what-the-controller-does-with-ls9-messages) |
| 2 | — | — | `0x33` | **Wake controller** | Empty payload seen on app connect, no reply. V44 firmware calls the wake routine. LUCI event `0x33` separately reports play state. |
| 2 | `0x3C` | `0x3D` | — | **Playback** | JSON: `{"source":4,"state":1,"volume":22,"url":"","title":"…","albumUrl":"https://…"}` — `state`: `0` = stopped, `1` = playing (paused also reports `0`; "paused" only exists in the event pushes). `title`/`albumUrl` are present while a track is loaded |
| 2 | — | — | `0x32` | Play radio preset | V44 firmware reads a slot byte (0–4) and selects controller source 17 |
| 2 | — | `0x3E` / `0x3F` | `0x3E` / `0x3F` | Previous / next | Empty push verified on a URL stream (31). V44 also routes source 2 and other sources above 30 here. Client-to-speaker actions are firmware-derived. See [Watching track keys](#watching-track-keys) |
| 2 | `0x41` | `0x42` | `0x43` | **Aux-In high sensitivity** ✓ | `0/1` — verified on a live speaker. App label "Aux-In trigger High Sensitivity". In V44 firmware it adds +6.9 dB of DSP gain on Analog IN ([details](HARDWARE.md#a100-dsp-chip-and-programs)) |
| 2 | `0x44` | `0x45` | `0x46`* | **Automatic firmware updates** | V44 read returned one byte `0`. The integration only reads the preference. |
| 2 | `0x47` | `0x48` | `0x49`* | **Multi-room mode** | V44 read returned one byte `0`. The firmware logs it as `Mutiroom_Mode` and stores it in flash. |
| 2 | `0x59`* | `0x5A` | `0x5B` | **Auto power on** | ack is JSON `{"AutoPowerOn":n}`; state also in device status |
| 2 | `0x60`* | `0x61` | `0x62` | **Switch L/R channel** | `0/1`; state also in multi-room `LRreverse` |
| 2 | `0x4B`* | `0x4E` | `0x4D` | **Power action** | A100 V44 values `0` standby ✓, `1` power-off (firmware only), `2` restart ✓. Standby uses the timer status path. See [power actions](HARDWARE.md#power-actions-on-v44) |
| 2 | `0x56`* | `0x57` | `0x58` | **Power-on source** ✓ | ack `{"PowerOnSrc":n}`; `0` = Last played, `1-5` = Presets, `6` = Bluetooth, `7` = Analog IN — all confirmed by cycling the app menu |
| 2 | — | `0x54` | — | Wi-Fi quality | Observed `{"RSSI":2}` and `{"RSSI":3}` without a corresponding request from the app. The controller pushes it whenever the rating from its 20 s LS9 `RSSI` poll changes |
| 2 | `0x8D` | `0x8E` | `0x8F` | **Standby timer** | Two-byte delay in minutes, high byte first. `FF FF` cancels. |
| 2 | `0x99`* | `0x9A` | `0x9B` | **Kleernet wireless band** ✓ | `0` = automatic, `1` = 2.4G, `2` = 5.2G, `3` = 5.8G (device-verified); state = `D83Fre` in the Kleernet JSON |
| 2 | — | `0x9D` | `0x9E` | **Disable auto aux** ✓ | `1` = Aux-In trigger **off** (inverted!) — verified on a live speaker; state = `DisAutoAux` in the Kleernet JSON |
| 3 | `0x01` | — | — | **Enter Kleernet pairing mode** | Empty payload, no direct reply. [V44 starts pairing](D83_RADIO.md#pairing-from-the-app), switching to chief first if necessary. Repeating the request restarts pairing on a chief. |
| 3 | `0x03` | `0x04` | `0x05` | **Multi-room state / UNPAIR a speaker** ✓ | get returns JSON `{"state":2,"LRreverse":0,"paired":[{"type":"A100","name":"…","ID":"…","volume":48,"channel":1,"battery":255}]}`. The **set `0x05` UNPAIRS** the partner whose **serial number** is given as bare ASCII (e.g. `SAAD11958`) — packet-capture verified, `paired[]` empties ~4 s later. It does *not* pair. A partner's `volume` follows the chief's volume (it lags by one poll during a ramp) |
| 3 | `0x06` | `0x07` | `0x08` | **B100 gain** ✓ | Raw 0–12 maps to −6 to +6 dB. The A100 stores it as signed dB, and the B100 applies it on a fixed ×0.17 trim ([firmware](HARDWARE.md#b100-firmware-v15)) |
| 3 | `0x09` | `0x0A` | `0x0B` | **B100 crossover** ✓ | Raw 0–100, f = round(40 Hz × 1.0162^code), 40–200 Hz. Direct writes verified at 15, 42 and 14. Toggling Bass Boost selects 14 (50 Hz) or 70 (123 Hz) |
| 3 | `0x0C` | `0x0D` | `0x0E` | **B100 phase** ✓ | Raw 0–100 maps to roughly 0–170°: a first-order all-pass at the crossover frequency. USB calls this `D83 B100 cross` |
| 3 | `0x10` | `0x11` | `0x12` | **Bass Boost** ✓ | Paired B100 uses JSON with ID and value 0 or 1. Without a B100 the integration uses `cmd bassboost 0` or `cmd bassboost 1` |
| 3 | `0x56` | `0x57` | — | **Kleernet config** | JSON: `{"D83Fre":0,"DisAutoAux":0}` — `D83Fre` = wireless band, `DisAutoAux` = inverted Aux-In trigger. NB: same cmd numbers as the *group 2* power-on-source triplet — the group disambiguates |
| 3 | `0x0F` | — | — | **Check P100** ✓ | fire-and-forget probe for a *wired* P100 partner speaker (independent of Kleernet pairing); confirmed to send no reply. The controller senses the wired P100 on pin PA09 with the amplifier enabled ([hardware notes](HARDWARE.md#controller-firmware-image)) |

`*` = inferred from the triplet pattern, not yet observed on the wire.

**What controller firmware V44 implements.** The tunnel dispatcher in the
recovered controller image (`FUN_0002262c`, see the
[hardware notes](HARDWARE.md#controller-firmware-image)) compares
`group << 8 | cmd` against a fixed set and logs anything else as
`tunnel: default`. The following handlers come from that image. Live
observations are marked separately in the table above.

| ID | What the firmware does |
|---|---|
| `0x0201` | Clears a status byte |
| `0x0205`, `0x0207` | Set an internal byte to `0xFF` |
| `0x020B` / `0x020C` / `0x020D` | Get / reply / set `standbyflag` at [settings offset `0x11`](A100_SETTINGS.md#settings-and-factory-defaults), factory default 1. Its effect remains unknown |
| `0x022D` / `0x022E` / `0x022F` | Read a zero-based preset / reply / store a slot byte followed by JSON. The store handler falls through to the list reply |
| `0x0230` / `0x0231` / `0x0232` | Read the preset list / list reply / play a zero-based slot |
| `0x0233` | Wake the controller (`Wakeup from …`) and set a `touch ext` flag. This is the `0x33` the app sends on connect. |
| `0x023E`, `0x023F` | Client actions for previous and next. On controller source 17 these step the preset index (cycles 0–4). |
| `0x0240` | **Set the device name**: the string payload is stored and passed to the LS9 as `WRITE_BT_DeviceName,<name>` |
| `0x0244` / `0x0245` / `0x0246` | Get / reply / set **`OTA_Auto_flag`**, automatic firmware updates, saved to flash |
| `0x024D` | `0` arms standby, `1` queues power-off key `0x23`, `2` cycles power. Both `1` and `2` build the same `0x024E` response before acting. Only `0` and `2` were tested |
| `0x0252` / `0x0251` | Update check. `0x52` can enter the same update path as `cmd update`, and `0x51` reports two update-state flags. **Do not send.** |
| `0x0305` | Unpair by serial, as documented above |
| `0x0308`, `0x030B`, `0x030E` | Set B100 gain (0–12), crossover (0–100) and phase (0–100). Each answers with the matching group 3 reply. |
| `0x0312` | Set Bass Boost (the binary twin of `cmd bassboost`) |

The [11 extra audio reads](HARDWARE.md#what-the-app-can-send-and-what-the-a100-answers)
tested in group 2 between `0x70` and `0x96` reached `tunnel: default`.
The standby commands `0x8D`–`0x8F` in that range work on the A100.

**A100 standby timer.** The app's four writes and the first matching replies
in the standby capture were as follows. The speaker also mirrored each set
on LUCI `0x70`.

| Frames (set → reply) | Request in hex | `timersty` | `delay` | `remain` |
|---|---|---|---|---|
| 206 → 212 | `00 05 00 02 8F 00 0F` | 1 | 15 | 14 |
| 303 → 309 | `00 05 00 02 8F 00 1E` | 1 | 30 | 29 |
| 403 → 409 | `00 05 00 02 8F 00 2D` | 1 | 45 | 44 |
| 505 → 511 | `00 05 00 02 8F 00 3C` | 1 | 60 | 59 |

Off is `{"timersty":0}`. Active replies include both the configured delay
and whole minutes remaining. With delay 60, `remain` decreased to 58 and
then 57. The [USB monitor](HARDWARE.md#service-usb) also saw this countdown.
The generic single-byte setter cannot encode these requests.

**Cancel** appears beside the countdown in the app's power menu. In the
separate cancellation capture, frame 260 sent `00 05 00 02 8F FF FF` while
the 60-minute timer was active. Frame 265 returned `{"timersty":0}` and
the subsequent menu read at frame 414 confirmed it. USB showed `ID:028f`
followed by the same off state. Wireshark displays the cancel request with
`studioart.timer == 0`. The two bytes on the wire are both `FF`.

Beware: a first capture-only analysis mapped `0x36` to the Aux-In trigger and
`0x9E` to loudness — live testing showed it is the other way round, with `0x9E`
being the *inverted* "disable auto aux" flag. Don't trust UI-order heuristics.

Note: sending a *get* of a settings triplet makes the StudioART app (if open
and subscribed to the mirror channel) briefly flicker the corresponding toggle
— the mirror wraps the empty get frame and the app seems to misrender it. The
official app causes the same effect on other clients when it polls; it is
cosmetic and the device state is untouched. To keep the app usable alongside
Home Assistant, the integration reads the loudness/high-sensitivity triplets
at most once a minute and relies on mirror pushes in between.

### 2. ASCII "telnet" control (valid from A100 firmware V41+, S100 V63+)

Send `cmd <text>\r\n` to port 50007:

```
cmd volume 0-100        cmd volup            cmd voldown
cmd maxvolume 1-100     cmd play             cmd pause
cmd source preset 0..4  cmd source BT        cmd source aux
cmd url <URL>           cmd loudness         cmd bassboost 0,1
cmd timerstandby        cmd power
```

S100 also supports `cmd source TV|hdmi1|hdmi2|hdmi3`.

**Full ASCII vocabulary of A100 controller firmware V44.** Decompiled from the
controller image in the official update file (see
[hardware notes](HARDWARE.md#controller-firmware-image)). The parser accepts
these words after `cmd `. Most are undocumented and untested.

| Group | Words |
|---|---|
| Playback and source | `source aux` / `source BT` / `source preset N`, `play`, `pause`, `playstate`, `volume`, `volup`, `voldown`, `volumedb`, `maxvolume`, `preset`, `getpreset`, `url`, `spotifysave`, `spotifyplay` |
| Sound | `loudness`, `bassboost`, `auxhs`, `dsp2plus1`, `dsp2plus0` |
| Power and timers | `timerstandby`, `testtimerstby` |
| Network and LS9 | `Libre_WAC`, `Libre_WIFI`, `Libre_LAN`, `setwlan`, `telnet`, `opentelnet`, `closetelnet`, `RSSI`, `multiroom` |
| Kleernet and hardware | `D83`, `D83master`, `D83slave`, `dect_speaker`, `batpin`, `keyvalue`, `disableAutoSwitchAux` |
| **Destructive** | `factoryreset`, `update` (replies `cmd update start` and enters the update path), `OTAmode`, `usetesturl` (switches to a test update URL) |

Do not send the destructive words to a speaker you want to keep working.

**What the undocumented words do (A100 V44).** Decompiled handler bodies;
"live" means tested on an A100 V44 pair. The reply is a group `0x00FF`,
command `0xFF` console frame unless the row says otherwise.

| Word | Kind | Behaviour |
|---|---|---|
| `playstate` | read, **live** | `get playstate:%d OK`. Returned `1` while AirPlay was playing |
| `RSSI` | read, **live** | `get RSSI:%d OK`, the Wi-Fi signal in dBm from the last LUCI `0x97` answer, e.g. `-67`. Same value as the LUCI query |
| `volume` (no argument) | read, **live** | `get volume:%d OK` |
| `maxvolume` (no argument) | read, **live** | `Volume max get:%d OK`, `100` by default. With an argument it sets the volume limit (clamped to 100) and saves it |
| `getpreset N` | read, **live** | 1–5 read individual slots. V44 maps 6 to the combined list. USB logs `get preset <data> OK` and the console reply carries the data alone (`0x3BA36`). The tested empty slots gave blank data |
| `volumedb` | unclear | The decompiled branch is tangled with the `source preset` path. Not tested |
| `testtimerstby N` | action | Arms the standby timer in mode 1 with value N. Unlike `timerstandby` it does not save to NV or tell the LS9 |
| `multiroom N` | action | Sets the multiroom flag and pushes group 2 `0x48`, the same state as the `0x47`/`0x48` multiroom mode |
| `keyvalue N` | action, **live** | Injects key code N into the touch-key handler, exactly like a touch (see the [key codes](HARDWARE.md#controller-firmware-image)), and echoes `keyvalue N`. `keyvalue 31` / `30` skip to the next / previous track in Spotify (controller sends LUCI `Play Control` `NEXT` / `PREV`) |
| `spotifysave N` | action | N < 5: sends `FAV_SAVE:N` to the LS9 (LUCI `0x46`) and saves the current Spotify item to favourite N |
| `spotifyplay N` | action | N < 5: plays Spotify favourite N |
| `disableAutoSwitchAux 0\|1` | action | Turns automatic switching to Analog IN off or on. V44 stores the flag, pushes the new state to network clients and answers with the text. The [detection](HARDWARE.md#a100-dsp-chip-and-programs) runs in the controller, not the LS9 |
| `dsp2plus1` / `dsp2plus0` | action | Sets a "2+1" flag and re-applies the Bass Boost DSP block. Probably a subwoofer mode |
| `batpin N` | **never send** | Drives the battery charge-control pin: N ≥ 1 sets it, 0 floats it (`battery pin float`) |
| `setwlan`, `telnet`, `D83master`, `D83slave`, `dect_speaker` | action | Network or Kleernet role changes. Not tested |

**Max volume limit on A100 V44.** Sending `cmd maxvolume\r\n` returned
`{"cmd":"Volume max get:100 OK\r\n"}` in a group `0x00FF`, command `0xFF`
frame. A second open port 50007 connection received the same reply.
The integration checks the message text because other console replies
share this ID. It ignores the LUCI `0x70` mirror of the read and refreshes
the cached limit after a mirrored write.

`bassboost` and `auxhs` sent **without** an argument do not read the state.
They parse the missing value as 0 and switch the feature **off**. Read Bass
Boost with group 3 `0x10` instead.

**Bass Boost on A100 V44** accepts `cmd bassboost 1\r\n` and
`cmd bassboost 0\r\n`. The [Revox sheet](https://support-revox.de/download/240/studioart-tcp/1474/studioart-tcp-befehle-1-02.pdf)
prints `basssboost` with three s characters. That spelling produced no
change in our [USB and TCP test](HARDWARE.md#bass-boost-over-tcp).
On success the speaker sends a group `0x00FF`, command `0xFF` console
frame such as `{"cmd":"BASS_BOOST:1 OK\r\n"}`. Port 7777 also mirrors the
ASCII request via `0x70`. Read group 3 `0x10` to confirm the current state.

### Paired B100 settings

On 2026-12-20, Studioart controlled a B100 V15/3 through an A100 V44
with another A100 also paired. Look up the one `type: "B100"` entry in
group 3 `0x04` by type, regardless of its position in `paired[]`. Its
fields included `ID`, `version`, `channel: 3`, `state: 1`, `gain: 6`,
`cross: 14`, `phase: 0` and `boost: 0`. The separate `volume` field stayed
at 0. Opening its settings page triggered a Bass Boost read.

Allow for a placeholder during startup. In the [offline restart replay](CONTROLLER_REQUIREMENTS.md#delayed-b100-replies-after-restart),
V44 returned `type: "B100"`, `name: "B100 Sub"`, `ID: ""` and
`version: "V0/0"` before receiving the settings. Wait for a nonempty ID
before using the zero crossover and phase fields or addressing the sub.

Studioart sends compact JSON such as `{"ID":"TESTSUB01","value":25}`
to port 50007. The reply contains the value and the same ID. The table
uses local capture frame numbers. The ID in this example is synthetic.

| Control | Set → reply frames | Raw values | App values |
|---|---|---|---|
| Gain | 378 → 382, 402 → 409, 432 → 438 | 4, 5, 6 | −2, −1, 0 dB |
| Phase | 516 → 520, 538 → 546 | 25, 0 | 45°, 0° |
| Bass Boost | 602 → 608, 618 → 626 | 1, 0 | On, off |

A second cycle at frames 1007 and 1167 confirmed the crossover change in
both `paired[]` (1036, 1192) and `0x0A` replies (1057, 1211). The app sent
no `0x0B` command. The [controller](HARDWARE.md#paired-b100-controls)
derives the crossover code from the boost state. Port 7777 mirrors the
settings requests via `0x70`. Confirm changes by refreshing paired status.

### Direct B100 crossover

On 2026-12-20 an A100 V44 with a B100 V15/3 and a second A100 accepted
group 3 `0x0B` independently of Bass Boost. Send the paired B100's ID
with an integer `value`, for example `{"ID":"TESTSUB01","value":42}`
(synthetic ID). Keep the original value for restoration. The reply
`0x0A` includes the ID and value. Verify via a fresh `0x09` read and
the B100's `cross` in the `0x04` paired status.

| Code | Write | LUCI mirror | First reply | Paired status | Later read |
|---|---|---|---|---|---|
| 15 | 94 | 96 | 100 | 117 | 193 |
| 42 | 203 | 205 | 207 | 223 | 347 |
| 14 (restore) | 357 | 359 | 363 | 380 | 444 |

These are frame numbers in the separate direct crossover capture. The
speaker fanned out replies to multiple connections. Code 42 held for
over 13 seconds across fresh connections. Gain remained 6, phase 0 and
boost 0. AirPlay stayed active at volume 50. The TCP replies report
the A100's state. V44 builds its reply before sending the radio command.
The [firmware trace](HARDWARE.md#paired-b100-controls) shows that the
B100 saves the code, but an A100 accepting a fresh B100 info report
can overwrite it, as can changing Bass Boost. Recheck `cross` after
either partner joins or leaves. In the [offline V44 replay](CONTROLLER_REQUIREMENTS.md#dual-partner-replay),
loss of the second A100 alone reset 42 to 70 with boost on. A live
power cycle and acoustic response remain untested.

## Port 7777 — event/push channel

Message-framed, asymmetric headers:

```
client -> speaker:  [00 00 VV][OP][00 00 00 00][uint16 len LE][payload]
speaker -> client:  [00 00 VV][uint16 OP BE][ST][uint16 crc][uint16 len BE][payload]
```

`VV` is `0x02` for most ops (`0x01` for the legacy volume query `0x40`). The
client sends zero checksum bytes. The integration checks nonzero incoming
checksums, skips up to three mismatched frames in a row and reconnects on
the fourth. All 3,079 complete speaker frames
examined in the local TCP payloads matched the checksum below.

Read both bytes at offsets 3–4 in speaker frames. All captured client requests
use a low ID at offset 3 and a zero at offset 4. The encoding of larger IDs in
that direction remains unverified.

**Speaker frame fields, from the LS9 serializer.** The decompiled
`luci_service` builds every outgoing frame the same way. Bytes 0–1 are a
16-bit **remote ID**: `0x0000` on port 7777 and `0xAAAA` on the internal
UART to the controller. Byte 2 (`VV`) is the LUCI **command type**. Libre's
convention of 1 = get and 2 = set fits the `0x01` volume query, but the
firmware does not name the values. The checksum is **CRC-16/XMODEM**
(polynomial `0x1021`, initial value 0) over the frame with the two CRC bytes
removed. The captured Cast notification `00 00 02 01 EE 01 30 91 00 00`
carries `0x3091`, which this algorithm reproduces. The LS9's UART reader
skips the check when the CRC field is zero unless NV `CRCenable` is set.
This probably explains why zero checksums from network clients are accepted,
though the TCP parser has not been decompiled. See the
[hardware notes](HARDWARE.md#ls9-to-controller-link) for the UART side.

The status byte `ST` (consistent across every capture): `0` = unsolicited
push, `1` = reply to a request (e.g. the `0x03` handshake, the `0x40` volume
query, the empty ack of a `0x6A` send), `2` = error / not supported.

| Op | Direction | Meaning |
|---|---|---|
| `0x03` | c→s | subscribe/handshake (empty payload) |
| `0x0A` / `0x32` | s→c | source changed push — payload is the ASCII source id (e.g. `"19"`). `0x32` first sends a transient **`"0"`** at the start of a source switch or an AirPlay session, ~0.1–3 s before the real id; the playback JSON never reports `0`, so ignore it |
| `0x2A` / `0x2D` | s→c | **"PlayView" push**: `{"CMD ID":3,"Title":"PlayView","Window CONTENTS":{…}}` with now-playing metadata — `TrackName`, `Artist`, `Album`, `Genre`, `CoverArtUrl`, `TotalTime` (ms), `Current_time` (`-1`), `PlayState`, `Current Source`, `Shuffle`, `Repeat`, `PlayUrl` (e.g. `spotify:track:…`), capability flags `Next`/`Prev`/`Seek`, and `BitDepth`/`SampleRate`/`BitRate`/`Mime`. Sent twice, once per op, in bursts of 2–3 on every play-state change |
| `0x31` | s→c | playback position push in ms, ~1/second while playing |
| `0x33` | s→c | play-state push — **ASCII `0` = playing/active, `1` = stopped, `2` = paused** (NB: a *different* enum than the playback JSON's `state`!). Fires for AirPlay/Spotify too, enabling instant state in HA. Stock Spotify reports `1` when it stops a source, and standby produces it too. It can also precede a new session, so the integration ignores it |
| `0x40` | c→s (`VV=0x01`) | volume query — reply payload is the ASCII volume; also pushed on volume changes. Volume changed on an **AirPlay sender** arrives *only* as these pushes (no mirrored `0x2A` set), in steps of ~6 during a ramp; the playback JSON trails by ~0.2–0.5 s |
| `0x46` | s→c | `SPEAKER_ACTIVE,<source id>` push |
| `0x67` | s→c | DDMS / channel status: `FREE,STEREO,<concurrent-SSID>` (DDMS state, channel). **Not a change event**: the speaker sends it ~0.1 s after *every* group 3 / `0x03` get from any client (161 of 161 times across the captures) and in answer to `SETSTEREO`/`SETLEFT`/`SETRIGHT`. Only a changed value carries information. Cause: while answering a multi-room read, the controller sends `SETSTEREO` to the LS9 over the UART, and the LS9 copies its `0x67` reply to all clients ([host link](HARDWARE.md#traffic-observed-on-the-link)) |
| `0x6A` | c→s | send a bare ASCII command — **this is how the app sends `SETSTEREO` / `SETLEFT` / `SETRIGHT`** |
| `0x70` | s→c | **mirror push**: wraps every binary frame the speaker *receives* on port 50007, from any client — sets carry the new value, so subscribers learn about every change instantly. Gets are mirrored too, **including the subscriber's own polls** — a client that treats every mirror frame as "something changed, re-poll" polls itself in a loop |
| `0xD0` | c→s | ASCII query, e.g. `READ_fwdownload_xml` → `fwdownload_xml:http://update.revox.de/Studioproducts/A100ATMEL/fw_update.xml` |
| `0x97` | c→s / s→c | Wi-Fi strength, type 1 query with empty payload, ASCII dBm reply |
| `0xD1` | s→c | Bluetooth event push, e.g. `btdisconnect` |
| `0xDB` | c→s | `zone volume control` — the app sends it empty when opening the speaker settings; the speaker answers with status `2` (not supported in this setup) |
| `0xE6` | s→c | sample rate push when a stream starts, e.g. `48000` |
| `0x01EE` | s→c | empty `CastSetupStartNotification` (firmware name), status 1, seen around playback start |

The integration keeps a persistent subscription on this channel: when you flip
a toggle in the StudioART app, the mirrored set frame updates the Home
Assistant entity immediately, and a debounced poll picks up anything that
can't be decoded from the mirror alone.

### Volume replies with multiple connections

On the A100 running p3957, use **one LUCI connection per speaker per
client IP** for volume reads. Two subscriptions from the same Mac each
received their own `0x03` acknowledgement. When the second socket sent
`0x40`, the first received the status-1 reply in 5 ms. After closing the
first and opening a third, the third received replies to both clients'
queries. Connection age alone does not predict which socket wins.

The p3957 `luci_service` Thumb code explains the distinction.

* Subscription handling passes the current client to the packet builder
  at `0xCC1C`. The volume read uses the cached message box at `0xA470`.
  The network callback at `0xA694` leads through `0xD0E4` to `0xCF14`.
* The loop at `0xCF86` compares client IP text at `0xCFF0` and passes
  the first matching entry to the packet builder at `0xD01A`. An offline
  replay with stubbed library calls and two synthetic clients selected
  the first of two matches, either sole match, and neither on a miss.
* Closing the extra local subscriber restored the stock volume check on
  the same boot. Both the controller and `READ_current_volume` returned
  20 during the timeout. Neither proves receipt of a `0x40` reply.
  The original overlapping process was not identified.

Home Assistant already polls volume on its persistent event connection.
Avoid running a second subscriber on that host while diagnosing volume.
An independent connection from a different host can be used for testing.

### The port-7777 protocol is Libre "LUCI"

The network/streaming board inside every STUDIOART speaker is a **Libre
Wireless Technologies (LWT) "LibreSync"** Chromecast-built-in module, and the
port-7777 event channel is Libre's **LUCI** protocol. The daemon that serves
it is `/system/bin/luci_service`, recovered from the LS9 firmware image
(`fw/83_IMAGE_NETWORK`, build `3957` = the `LS9 V3957` in the device status).

`luci_service` carries a static **message table** (a `{name, id, …}` array in
`.data`) that maps every LUCI message name to a numeric **message id — and the
message id is the `Op` field above.** This was confirmed by eleven
independent matches against ops already verified on the wire:

| Op (verified) | LUCI name | Op (verified) | LUCI name |
|---|---|---|---|
| `0x2A` / `0x2D` PlayView | `RemoteUI` / `RemoteUIPlay` | `0x67` channel status | `ddms status` |
| `0x31` position | `Current Time` | `0x6A` bare-ASCII send | `speaker type` |
| `0x32` source | `Current Source` | `0xD0` `READ_*` query | `NV Read` |
| `0x33` play state | `Play Status` | `0xD1` bt event | `BT` |
| `0x40` volume | `volume control` | `0xE6` sample rate | `AUDIO_OUTPUT_FS` |
| `0x70` mirror | `Tunnel Data` (the mirror is LUCI "tunnelling") | | |

Two names refine the existing table: `0x46` ("SPEAKER_ACTIVE,…") is LUCI
**`host App control`**, and `0x70` is **`Tunnel Data`** — the "mirror" is the
LUCI tunnel feature (paired with `Tunnel Start` `0x6F`).

**Recovered ops (firmware-derived, unverified on hardware unless noted).**
The table includes IDs above 255. A name alone does not establish whether the
speaker accepts that ID from a network client.

| Op | LUCI name | Use |
|---|---|---|
| `0x14` / `0x15` | `DEEPSLEEP_START` / `DEEPSLEEP_END` | deep-sleep transitions |
| `0x16` / `0x17` | `NET_STANDBY_START` / `NET_STANDBY_END` | **network standby** enter/leave |
| `0x18` | `STANDBY_STATUS` | standby state query/push |
| `0x25` | `Gracefull Shutdown` | clean shutdown |
| `0x41` `0x42` `0x44` `0x45` | `FwUpgrade`, `Firmeware_progress`, `HostImage_Ready`, `RequestForFirmwareUpgrade` | firmware-upgrade handshake |
| `0x48` / `0x49` | `TriggerWifiScan` / `GetWifiScanResults` | Wi-Fi scan |
| `0x62`–`0x69` | `ddms …` (`internal`,`rate adapt`,`ddms`,`ooh master`,`ooh slave`,`status`,`groupid`,`ssid`) | **multi-room/stereo-pair (DDMS) engine** |
| `0x6A` | `speaker type` | carries the pairing ASCII (see below) |
| `0x6C` | `StereoPair Mode` | stereo-pair mode get/set |
| `0x72` / `0x73` | `RebootRequest` / `OnReboot` | **reboot** (LUCI path; the binary `group 2 0x4D=2` is the other) |
| `0x7C` / `0x7D` | `netstatus` / `net conf` | network status/config |
| `0x7F` | `Forget network` | drop saved Wi-Fi |
| `0x8C` / `0x8D` | `WPS_STATUS` / `WPS Triggger` (sic) | WPS |
| `0x96` | `FACTORY_DEFAULT` | **factory reset** (destructive) |
| `0x97` | `RSSI` | signal query/push |
| `0xCF` | `LED Control` | brightness/LED |
| `0xD2` | `DMR Reboot` | DLNA renderer restart |
| `0xD6` `0xD7` `0xD8` `0xDD` | `ShareMode`, `PairMode`, `ddmsSlaveInformation`, `PairStatus` | **pair/unpair** state machine |
| `0xDB` / `0xDC` | `zone volume control` / `client zone volume` | per-zone volume in a group |
| `0xE7` `0xE8` | `CAST_SERIAL_NUM`, `BatteryPower` | serial / battery push |
| `0xEB` `0xEC` `0xEE` | `Localcheckupdate`, **`SPEAKER_FW_UPDATE`**, `FORCED_UPDATE` | **firmware-update trigger** (the app's "update now") |

**Two distinct IDs.** Two separate playback captures both contain
`00 00 02 01 EE 01 30 91 00 00`.
The 3957 LUCI table maps `0x01EE` to `CastSetupStartNotification` and
`0x00EE` to `FORCED_UPDATE`. The latter was absent from all 11 captures.
The timing alone does not establish what triggers the Cast notification.

**Pair/unpair grammar** (decompiled from
`LucicontrolServer::IncomingHouseKeeping`). The ASCII verbs are **split across
three different ops** — they are *not* all on `0x6A`:

| Op | LUCI name | Verbs (payload length must match exactly) |
|---|---|---|
| `0x64` | `ddms` | `SETMASTER`(9), `SETSLAVE`(8), **`SETFREE`(7)**, `JOINTO`(6), `JOINALL`(7), `JOINNEXT`(8), `JOINNEXTLEFT`(12), `JOINNEXTRIGHT`(13), `DROPALL`(7), `DROPME`(6) |
| `0x6A` | `speaker type` | `SETLEFT`(7), `SETSTEREO`(9), `SETRIGHT`(8) — the channel assignment the integration already sends |
| `0x6C` | `StereoPair Mode` | `MASTERLEFT`(10), `MASTERRIGHT`(11), `SLAVELEFT`(9), `SLAVERIGHT`(10) |

So **unpair / leave a group = `SETFREE` on op `0x64`** (`DROPALL` runs the same
code path; `DROPME` is the leave-only variant). Sending `SETFREE` on `0x6A` is
silently ignored — that op only compares the three channel verbs.

The parser checks the payload length with an **exact** comparison
(`param_5 == 7` for `SETFREE`, etc.) and logs `… invalid datalen` otherwise, so
the payload must carry the bare verb with **no NUL terminator and no CRLF**.

State machine and guards, also from the decompilation:

- Group state `0` = **free**. `SETMASTER`/`SETSLAVE` are rejected unless the
  device is free — `device is not in free state, cannot be made master/slave`.
- Channel state: `0` = stereo, `1` = left, `2` = right. While the device is in
  stereo-pair mode a channel change is refused with `device is in stereo pair
  mode. type change not allowed`.
- Every state change arms a **35-second `StateChangeTimer`**; if the transition
  does not complete the device logs `Failed to do state change in … seconds…
  free the device internally` and **falls back to `SETFREE` on its own**. So a
  half-finished pairing self-heals after ~35 s.
- `SETSTEREO` additionally emits a `0x6C` (`StereoPair Mode`) message and
  writes NV items `0x20` (speaker channel type) and `0xCA` (`StereoPairMode`).
- `0x65`/`0x66` (`ddms ooh master`/`slave`) set the DDMS multicast group to
  `239.255.255.251:3000` (NV `0x1F`); `0x68` (`ddms groupid`) writes that NV
  directly.

The resulting pair state is reported by `ddms status` (`0x67`) as one of
`FREE,` / `STEREO,` / `LEFT,` / `RIGHT,` / `MASTER,` / `SLAVE,` — which is why
the current `0x67` parser sees `FREE,STEREO,<ssid>`.

### DDMS — how a stereo pair actually forms

The LUCI ops above only *steer* the pairing; the pair itself is run by the
**DDMS** subsystem (`LSDeviceService` + `libddms_rtp.so`), which is a separate
master/slave link between the two speakers:

- **Discovery** is the SSDP-like probe already documented on UDP 1800, with
  search target `ST: urn:schemas-upnp-org:device:DDMSServer:1`. A speaker finds
  its partner by SSID or zone id (`DDMSClient::createSocket() client searching
  for ssid %s` / `for zone id %s`).
- **Transport** is then a direct TCP link: the master listens/accepts and the
  slave connects (`SO_BINDTODEVICE` to the active interface; falls back to Wi-Fi
  Direct/p2p when the master's WLAN IP isn't reachable).
- **The pairing message is a CRLF `KEY:VALUE` block** (same shape as the LSSDP
  banner), built by `DDMSMaster::setupStereoPair`:

  ```
  SPTYPEUPDATE:Y
  SPTYPE:LEFT | SPTYPE:RIGHT | SPTYPE:STEREO
  CONCOUNT:1
  IP:<master ip>
  …
  ```

  `CONCOUNT` is the connection count: `1` for a stereo pair, `32` for a
  multi-channel master, `0` to clear. `CONCOUNTUPDATE:Y` announces a change.
  Other keys in the same family: `SSID:`, `PORT:`, `State:`, `MRAMode:`,
  `DDMSConcurrentSSID:`.
- **Keepalive**: the slave expects periodic `ALIVE`/`MALIVE` messages
  (`PING`/`RECONNECT`/`CLEAR` also exist). If they stop, the slave logs
  `no ALIVE msg from master…` and **frees itself** — the timeout is NV item
  `0xCB` (`StereoPairTimeOut`). This is why a pair dissolves on its own when the
  partner is switched off.
- **`DDMSMaster::handleClient only one client allowed in stereo pair`** — a
  stereo pair is hard-limited to exactly one partner, which matches the single
  entry the integration sees in the multi-room `paired[]` array.
- Issuing `MASTERLEFT`/`MASTERRIGHT` internally does a `SETFREE` first, then
  re-arms — so re-pairing does not require an explicit unpair.

Two incidental details worth recording: `SendMBResponse(…, 0x6C, 2, …)` is used
for failures, so **status byte `2` in a 7777 reply header means error**; and
`setupStereoPair` special-cases current-source ids `25` (Analog IN, already
known) and **`14`** — an otherwise unidentified source id.

### `0xD0` / `NV Read` — a named property store (read *and* write)

Op `0xD0` is far more than the single `READ_fwdownload_xml` we knew about. The
handler (`IncomingHouseKeeping` case `0xD0`, decompiled) supports **two** verbs
against `LibreEnv`, the on-device property store:

- `READ_<name>` → replies `<name>:<value>` (via `GetEnvItemByName`).
- `WRITE_<name>,<value>` → sets the item (via `SetEnvItemByName`), then replies
  with the read-back `<name>:<value>`. The payload is split on the **first
  comma**. On failure either verb replies with **status byte `2`** (error).
  Writing the value already stored also gives status `2`, because `LibreEnv`
  returns 1 for an unchanged value. The read-back comes from `LibreEnv`'s RAM
  copy and does not prove the flash write succeeded.

The property namespace is **255 named items** (the full `LibreEnv` name table).
That turns `0xD0` into a broad, low-effort monitoring surface over the channel
the integration already speaks. The monitoring-relevant items:

| Group | NV items (use `READ_<name>`) |
|---|---|
| Firmware / versions | `Firmware_version`, `FwVersion`, `MCUVersion`, `CUSTVersion`, `SPKFWVersion`, `GCASTVersion`, `cast_version`, `Hardware_version`, `HardwarePlatform` |
| Identity | `Serial_num`, `Model`, `Model_num`, `Manufacturer`, `Brand`, `ProductName`, `ProductType`, `SingleSpeaker`, `FriendlyName`, `uuid` |
| Playback state | `current_volume`, `current_mute`, `PlayerState`, `LastPlayedURL`, `Scene_Name`, `RebootSource` |
| Multi-room / DDMS | `StereoPairMode`, `StereoPairTimeOut`, `ddms_sp_type`, `ddms_channel`, `ddms_SSID`, `ddms_BAND`, `ddms_rate`, `zoneid`, `mramode`, `hostpresent` |
| Network | `ssid`, `netif`, `activeinterface`, `wifiband`, `IPADDR`, `staticip`, `netmask`, `gateway`, `primdns`, `secdns`, `Country` |
| Feature flags | `telnet`, `GoogleCast`, `SpotifyEnabled`, `airplay`, `WACMode` |
| LEDs | `LEDControl`, `LED_INTENSITY`, `LED_RGB`, `LED_FLASHING`, `LED_AMBER`, `LED_WHITE`, `LED_DEVICE` |
| Presets / favourites | `GEN_FAV_0`…`GEN_FAV_9`, `SPT_Preset1`…`SPT_Preset3` |
| Bluetooth | `BT_DeviceName`, `REMOTE_BD_ADDR` |
| Update | `fwdownload_xml`, `fwupdate_link`, `otaupdate_link`, `ScheduledUpdateTime`, `fwupdate_success` |

The CLI carries the full 255-name table:

```bash
revox_cli.py <ip> nv FwVersion          # read one item
revox_cli.py <ip> nvdump                # curated monitoring set
revox_cli.py <ip> nvdump live           # items seen populated on a real A100
revox_cli.py <ip> nvdump all --set      # probe all 255, hide empties
revox_cli.py <ip> nvwrite LED_INTENSITY 5
revox_cli.py - nvlist ddms              # offline name/UID search
```

Values that are secrets or personally identifying (Wi-Fi PSK, tokens, UUIDs,
URLs, GPS) are **masked by default** so `nvdump` output is safe to paste into an
issue; `--show-secrets` opts back in. Writing network- or boot-critical items
(`ssid`, `passphrase`, `netif`, `staticip`, `factory_reset`, `BT_CONTROLLER`, …)
and items for the controller link, shell access, firmware updates and device
identity (`hostpresent`, `CRCenable`, `telnet`, `fwdownload_xml`, …) requires
`--force`. `readq` accepts only `READ_` queries. Some items only take effect after a service or speaker restart, so a
successful read-back is not proof the change is live.

**Where the values live, and how the name table was verified.** Defaults come
from `/lsync/FENV.bin`. Overrides live in the `cenv` / `senv` MTD partitions —
note these and `fenv` do *not* appear in the
firmware's own `mtdparts`; a real A100 has 18 partitions, not 14. Each is a
sequence of **2048-byte slots**:

```
offset 0:      "SENV" magic
each 0x800:    [uid u8][flag u8][value bytes … NUL]
               flag 0xFE = live, 0xFC = superseded, 0xFF = erased
```

**`uid` is a 1-based index into the `LibreEnv` name table**, which is what makes
the ordering load-bearing. This was confirmed by dumping the partitions off a
real A100 and matching 8/8 anchors against the `SetEnvItemByID()` calls
decompiled from `luci_service` (`0x02` `ssid`, `0x0C` `FwVersion`, `0x12` `uuid`,
`0x1F` `zoneid`, `0x20` `ddms_sp_type`, `0xCA` `StereoPairMode`, …). The device
also confirmed the integration's own parsing: `FwVersion` = `p3957` and
`MCUVersion` = `44`, matching the `LS9 V3957 / Controller V44` it displays.
`tests/test_nv.py` pins those anchors so a future edit can't silently shift the
table. Superseded (`0xFC`) records keep **previous** values, which is a useful
audit trail — they are how we know a `GoogleCast=true` write had been made and
then reverted by the device.

Two related debug hooks on the same channel: **op `0xFA` (`Log Dump`) with
payload `"1"` runs `system("start adbd")`** — a network ADB enable, mirroring
the `select_telnet_adb.asp` web page — while `"0"` uploads logs to a hard-coded
Libre FTP server and `"USBLOGS"` dumps `logcat`/`dmesg` to a USB stick.

## The speaker is two computers

This is the single most useful thing to know before hunting for more commands.

| | Libre **LS9** board (Linux) | **ATMEL** host MCU |
|---|---|---|
| Runs | Wi-Fi, streaming, AirPlay/Spotify/Cast, DDMS | Revox-specific hardware |
| Owns | **port 7777 (LUCI)**, the NV store | **port 50007 (group 2/3)** |
| Features | multi-room over Wi-Fi, NV items, LED, standby | **Kleernet radio**, battery, loudness, aux, volume knob, power |
| Firmware | `LS9 V3957` (what we dumped) | `Controler V44` (device status `mcuType: 1`) |

The evidence points to a **UART** (the daemon references both `/dev/ttyS0`
and `/dev/ttyS1`, NV `HOST_BAUDRATE`, `UART_Mode`,
`hostpresent`, `xmodem_pkt_size`; LUCI messages `Host version info`,
`HostImage_Ready`, `host App control`, `UART_READY`). The Linux side proxies
port 50007 through to the MCU — LUCI is, by design, Libre's *host controller*
interface. The controller opens port 50007 itself: at boot it sends LUCI `Tunnel Start`
(`0x6F`) with the payload `50007`, and every binary request then reaches it
wrapped in `Tunnel Data` (`0x70`). The LS9's `luciUART` log shows this
directly. The decompiled UART code confirms the framing on the LS9 side. LUCI frames
with remote ID `0xAAAA`, a CRC-16/XMODEM checksum and an NV-selected baud
rate between 9600 and 115200. The controller's service log names port 50007
requests as `tunnel: 02xx`, i.e. they reach it as LUCI `Tunnel Data`. The
[hardware notes](HARDWARE.md#ls9-to-controller-link) separate these firmware
facts from the board wiring, which is still unmeasured.

Previous searches for `Kleernet`, `timersty`, `PowerOnSrc`, `DisAutoAux`,
`basssboost`, `maxvolume` and `timerstandby` found no matches in the Linux
rootfs or the 125 MiB `app` partition (mounted at `/system/chrome` by
`sbin/mount_partition.sh`). This supports the controller hypothesis alongside
the `A100ATMEL` update path. App captures can establish what each command
does even while the exact division of work between chips remains open.

> Provenance & scope: everything in the LUCI sections above is decompiled from
> the shared LS9/LibreSync network image and applies to port 7777 only.

## Replies the Studioart app recognises

Studioart 1.6.0 for iOS dispatches port 50007 replies in one Dart function
(`App.framework` address `0x166508`). It compares the group and the reply
command against these 49 pairs, in this order. **Bold** pairs are not in
the tables above.

| Group | Reply commands |
|---|---|
| 2 | `0x38` `0x9A` `0x42` `0x35` **`0x7D` `0x80` `0x97`** `0x9D` **`0x7A` `0x91` `0x71` `0x74`** `0x48` **`0x94` `0x83` `0x88`** `0x54` **`0x8B`** `0x5A` `0x57` `0x61` `0x2A` `0x29` `0x3D` `0x31` `0x8E` |
| 3 | `0x57` **`0x51` `0x54` `0x41` `0x44` `0x47` `0x4A` `0x4D` `0x5A` `0x5D` `0x61` `0x64`** `0x04` `0x11` `0x07` `0x0D` **`0x3E` `0x2F` `0x32` `0x3B` `0x38` `0x35` `0x02`** |

On the chief A100 (controller V44), reading the 11 new group 2 settings
(`0x70` … `0x96`) returned nothing. The controller logged
`tunnel: default` for each. The earlier group 3 sweep also found the new
group 3 replies silent on the A100. They probably belong to the S100 and
B100. The app's method names (`sendBass`, `sendTreble`, `sendCenterGain`,
`sendTvBoost`, `sendHDMI1Boost`, `sendWidenEffect`, `sendXStereo`,
`sendAllGainA100`, `sendAllDistA100`, `sendAllSubGain`, `sendD83Phase`, …)
suggest what they are. The paired B100 settings page used the lower IDs
documented above. The S100 firmware now identifies six more group 3
replies below. The app does not handle group 3
`0x0A`, although the A100 answers get `0x09`.

### S100 partner settings

These six group 3 triplets are from the S100 controller image
(`mcuV3200`). They use a single value byte for sets and replies.
They still need a live S100 capture. Keep them separate from the
[A100's ID-based JSON](#paired-b100-settings).

| Get | Reply | Set | S100 setting | Value | Setter file offset |
|---|---|---|---|---|---|
| `0x2E` | `0x2F` | `0x30` | A100 gain | Signed byte | `0x6A128` |
| `0x31` | `0x32` | `0x33` | A100 distance | 0–100 in 0.1 m steps | `0x6F60C` |
| `0x34` | `0x35` | `0x36` | External sub distance | 0–100 in 0.1 m steps | `0x6F5E0` |
| `0x37` | `0x38` | `0x39` | B100 distance | 0–100 in 0.1 m steps | `0x6F5B4` |
| `0x3A` | `0x3B` | `0x3C` | B100 gain | Signed byte | `0x6D704` |
| `0x3D` | `0x3E` | `0x3F` | Enable B100 | 0 or 1 | `0x6F588` |

In `S100_host.bin`, the command comparisons at `0x18A90`–`0x18B74`
lead to the same setters as the named console commands at
`0x14824`–`0x149A0`. The reply dispatcher at `0x30520`–`0x30560`
selects the corresponding getters and sends one byte at `0x30714`.
Both gain setters clamp to −12…12 internally, while console help labels
0…12 as −6…+6 dB. The [Wireshark dissector](../tools/studioart.lua)
preserves raw bytes and shows negative signed values without assuming
a dB scale. See [S100 crossover and distance](HARDWARE.md#s100-control-of-the-b100).

## Discovery

The speaker advertises `_http._tcp` (:80), `_spotify-connect._tcp` (:9095),
`_raop._tcp` and `_airplay._tcp` (:7000) via mDNS, and answers an
SSDP-like "LSSDP" probe on UDP 1800 (banner includes `DeviceName`,
`FWVERSION`, `TCPPORT:2020`, `PORT:7777`, `SOURCE_LIST:LS9::f77fffff`).
The config flow uses the AirPlay/RAOP records (`am=RevoxA100`,
`model=RevoxA100`) to auto-discover, and you can also add by IP. The config
entry is keyed to the device serial (`SN`), so DHCP address changes are
followed automatically on rediscovery.

## A100 diagnostic reads

The LS9 V3957 answered a type 1, empty payload `0x97` request on the existing
port 7777 event connection. The request bytes were
`00 00 01 97 00 00 00 00 00 00`. Reply status 1 carried signed decimal
ASCII such as `-67` in dBm. Group 2 status reported quality code 3 at the
same time. These are separate readings. The internal UART's `0xFD` Wi-Fi
band/channel request produced no TCP reply in these trials.

The integration requests enabled diagnostics about once per minute.
Group 2 reads `0x44` and `0x47` returned zero on an A100 with MCU type 1
and controller V44. Their meanings come from the firmware. No setting was
changed to test the opposite values. The automatic update preference read
is distinct from `0x52`, which can initiate an update and is never polled.

## How the entities map to the protocol

| Entity | Backing command | Confidence |
|---|---|---|
| `media_player` | binary + ASCII `cmd …` commands, status reads and pushes | High |
| `sensor` Wi-Fi signal strength | LUCI `0x97`, type 1, signed dBm | Live LS9 V3957 |
| `sensor` Last reported audio sample rate | LUCI `0xE6` push, decimal Hz | Captured `48000` |
| `binary_sensor` Automatic firmware updates / Multi-room mode | group 2 reads `0x44` and `0x47` | V44, read-only |
| `button` Wake / Standby now | group 2 `0x33` empty / `0x4D` value 0 | **Verified on a live A100 V44 pair** |
| `media_player` next / previous track | ASCII `cmd keyvalue 31` / `30`, offered while the source is AirPlay (1) or Spotify (4) | **Verified on a live speaker** (Spotify) |
| `switch` Aux-In trigger | binary set `0x9E` **inverted** ("disable auto aux"), state = Kleernet `DisAutoAux` | **Verified on a live speaker** |
| `binary_sensor` Partner speaker paired | `paired[]` from group 3 / `0x03` (**not** event `0x67`) | **Packet-capture verified** |
| `button` Pair speaker | group 3 / `0x01` (enter Kleernet pairing mode) | **Verified on a live speaker** |
| `button` Unpair speaker | group 3 / `0x05` + partner serial (read from `paired[]` at press time — never configured) | **Verified on a live speaker** |
| `button` Unpair B100, `sensor` Paired B100 | group 3 / `0x05` + the B100's serial; the A100 firmware matches the serial against the stored B100 and sends its clear-pairing message. Added once a single B100 appears in `paired[]` | Firmware-derived (`0x39F9C`). The speaker button now ignores a paired B100 |
| `revox_studioart.unpair_speaker` service | same, with an optional explicit `serial` | **Verified on a live speaker** |
| `switch` Aux-In trigger high sensitivity | binary get `0x41` / set `0x43` | **Verified on a live speaker** |
| `switch` Loudness | binary get `0x34` / set `0x36` | **Verified on a live speaker** |
| `switch` Switch L/R channel | binary set `0x62`, state = `LRreverse` | **Confirmed on the wire** |
| `switch` Auto power on | binary set `0x5B` | **Confirmed on the wire** |
| `switch` Bass boost | B100 group 3 `0x12` or ASCII `cmd bassboost 0/1` without a subwoofer | Verified on A100 V44 with and without a B100 |
| `number` B100 gain / phase | Group 3 `0x08` / `0x0E`, read from `paired[]` | Studioart capture and controller readback |
| `number` B100 crossover (Hz) | Group 3 `0x0B`, read from `paired[].cross`. Shown as round(40 × 1.0162^code) Hz, with the code as an attribute | Opt-in on V44. Direct TCP and USB verification. Formula from B100 firmware |
| `select` Multi-room speaker setting | `SETSTEREO/SETLEFT/SETRIGHT` via event channel | **Confirmed on the wire**, state pushed back |
| `select` Power-on source | binary set `0x58`, state = `PowerOnSrc` | **Verified on a live speaker** (all indices) |
| `select` Kleernet wireless band | binary set `0x9B`, state = Kleernet `D83Fre` | **Verified on a live speaker** |
| `start_standby_timer` action and remaining time sensor | group 2 `0x8F` set and `0x8E` status | **App capture and USB readback on A100** |
| `cancel_standby_timer` action | group 2 `0x8F` with `FF FF` | **App capture and USB readback on A100** |
| `button` Restart | binary `0x4D` value `2` | **Confirmed on the wire** |
| `button` Check P100 | binary group 3 / `0x0F` | **Confirmed on the wire** |
| `sensor` Paired speaker (+ battery) | multi-room JSON `paired[]` | **Confirmed on the wire** |
| `number` Max volume limit | Read with `cmd maxvolume`, set with `cmd maxvolume N` | Read verified on A100 V44. Falls back to the last known value if unavailable |
| `sensor` Battery, Wi-Fi, IP, brightness | binary status reads | **Confirmed on the wire** |
| `binary_sensor` Battery charging (chief + paired) | battery byte `254` in status reads | **Verified on a live speaker** |

Battery byte encoding: `0-100` = state of charge, `254` = charging (the SoC
is not reported while charging), `255` = fully charged / on mains. The same
encoding is used for the partner in `paired[]`. Keep **polling** for battery
status. Neither charging capture showed a battery push. The V44 controller
contains [two LUCI `BatteryPower` templates](HARDWARE.md#controller-timers-on-a100-v44)
but no direct caller selecting either was found. After unplugging, the chief went from
`254` to a real SoC (`49`, then `48`).

The controller firmware confirms this encoding. `254` is its charging state
and `255` its "full" state, in which charging has stopped on the adapter.
On battery it reports a percentage computed linearly from the pack voltage.
The [hardware notes](HARDWARE.md#controller-firmware-image) give the formula
and the charge thresholds.

On A100 V44 the device status builder at `0x2CE1E` reads `STBY` from
[saved flag `0x11`](A100_SETTINGS.md#settings-and-factory-defaults).
It defaults to 1 and stayed at 1 during playback. The integration uses
playback state to distinguish playing from idle.

## The CLI — poke the speaker without Home Assistant

[`tools/revox_cli.py`](../tools/revox_cli.py) is a dependency-free script
speaking the same protocol:

```bash
python3 tools/revox_cli.py 192.168.42.163 status
python3 tools/revox_cli.py 192.168.42.163 volume 40
python3 tools/revox_cli.py 192.168.42.163 source aux
python3 tools/revox_cli.py 192.168.42.163 loudness 1   # binary 0x36
python3 tools/revox_cli.py 192.168.42.163 aux-trigger 0  # 0x9E, inversion handled
python3 tools/revox_cli.py 192.168.42.163 channel left     # SETLEFT via port 7777
python3 tools/revox_cli.py 192.168.42.163 watch            # live push events
python3 tools/revox_cli.py 192.168.42.163 readq READ_fwdownload_xml
# poke an unknown command:
python3 tools/revox_cli.py 192.168.42.163 get 2 0x47
python3 tools/revox_cli.py 192.168.42.163 bin 2 0x36 1
```

`watch` is the best tool for mapping the remaining unknowns: it decodes the
mirror pushes, so flip things in the StudioART app and read off the
`group/cmd/value` that each UI element sends.

The CLI refuses known risky commands and exits with status 1 unless
`--force` is given. This covers factory reset, firmware updates, network
setup, telnet, radio role and battery pin commands sent through `cmd`,
`raw`, `bin`, `get`, `event-op` or `fw-update`, more than one command per
line, and `keyvalue` codes the touch panel does not produce. `restart`
and standby stay available. The list comes from A100 V44 and LS9 p3957,
so unknown commands, including other S100 commands, still pass.

### Watching track keys

Run `python3 tools/revox_cli.py <speaker-ip> watch-keys` while a URL stream
is playing. It reads playback once (`0x3C`), then listens on that port 50007
connection. It prints source and state changes seen in playback replies
and empty group 2 key pushes. Swipe right across Play/Pause for next
and left for previous. Stop with Ctrl-C.

On an A100 V44 playing a silent MP3 via `cmd url`, USB confirmed both
injected keys. The following frames arrived **from** the speaker on
2026-12-20. The frame numbers refer to the local URL replay capture.

| Key | Request frame | USB | Port 50007 bytes | Response frames |
|---|---|---|---|---|
| Next | 245, `cmd keyvalue 31` | `next song` | `00 03 00 02 3F` | 266, 268, 269 |
| Previous | 345, `cmd keyvalue 30` | `previous song` | `00 03 00 02 3E` | 363–366 |

Each long-lived socket (poller, independent listener and URL sender)
received one copy per key. A short-lived command socket also received
Previous. The previous frame followed a console reply in the same TCP
segment. Parse every frame on **one** persistent socket to avoid duplicates.
Port 7777 mirrored the ASCII requests (247, 347). It carried no key pushes.
Never probe these IDs as reads, since sending them to the speaker can
change the track or preset.

Use the group 2 `0x3D` playback source to identify a URL stream. In this
test it was 31 while LUCI PlayView reported 17. See the [V44 source
handling](HARDWARE.md#controller-firmware-image).

## Resolved from firmware (verify on hardware before relying on them)

Decompiling `luci_service` (see *The port-7777 protocol is Libre "LUCI"*)
identified the message IDs for several previously-open items. They are
firmware-derived unless a bullet says it was verified on the wire:

- **Pair/unpair flow** — two separate mechanisms, don't conflate them:
  - **Kleernet (ATMEL, port 50007):** **`group 3 / 0x05` + the partner's
    serial in ASCII UNPAIRS** it (packet-capture verified, ~4 s to take
    effect). The app sends `group 3 / 0x01` to enter pairing mode.
    The bind then happens over the Kleernet radio.
  - **DDMS (Libre, port 7777):** `SETFREE` on op `0x64` (`ddms`) leaves a
    Wi-Fi group, alongside `SETMASTER`/`SETSLAVE`/`JOIN*`/`DROP*`; the
    `SETSTEREO`/`SETLEFT`/`SETRIGHT` the integration already sends stay on
    `0x6A`. Payload lengths are checked exactly and an incomplete transition
    auto-reverts to free after 35 s. `PairMode`/`PairStatus`/`ShareMode` are
    `0xD7`/`0xDD`/`0xD6`. This is *firmware-derived, not yet wire-verified*.
- **Firmware-update trigger** — `SPEAKER_FW_UPDATE` = `0xEC` (the app's "update
  now"); the upgrade handshake is `FwUpgrade` `0x41` → `Firmeware_progress`
  `0x42`, and the XML URL is read via `READ_fwdownload_xml` on `0xD0`.
- **Reboot** — `RebootRequest` = `0x72` (a LUCI alternative to the binary
  `group 2 0x4D` = `2` path).
- **Network standby** — `NET_STANDBY_START`/`END` = `0x16`/`0x17`,
  `STANDBY_STATUS` = `0x18` (distinct from the group-2 standby timer).
- **Factory reset** — `FACTORY_DEFAULT` = `0x96` (destructive).

## Still unmapped — contributions welcome

These use the **port-50007 binary triplet protocol**. Start with a
[capture of the app](HARDWARE.md#inspect-the-app-with-wireshark).

### What unpair / re-pair actually looks like on the wire

From a full packet capture of the StudioART app un-pairing and re-pairing a
partner speaker (Büro2, serial `SAAD11958`):

| t (s) | Direction | Event |
|---|---|---|
| 0.0 | speaker | `paired=[{name: Büro2, channel: 1}]` |
| **5.6** | **app → speaker** | **`group 3 / 0x05` payload `SAAD11958`** |
| **9.7** | speaker | **`paired=[]` — unpaired** |
| 12.2 | app → speaker | `group 3 / 0x01`, empty payload, no reply |
| **23.3** | speaker | `paired=[{Büro2, channel: 0}]` — re-pairing |
| 23.6 | speaker | `paired=[{Büro2, channel: 1}]` — paired |

What this establishes:

- **`0x05` + serial is UNPAIR.** An earlier mirror-only capture made it look
  like "pair" because the payload is the partner's serial; correlating with
  `paired[]` before and after shows it *removes* that partner. The effect is
  **not immediate** — about four seconds — so poll rather than assuming.
- **The app starts pairing over the network.** Between the unpair and the
  partner reappearing, the app sent exactly one control command (`0x01`) and
  three `READ_fwdownload_xml` queries on port 7777. Nothing else. The bind
  itself runs over the **Kleernet radio** between the two speakers.
  [Offline V44 replay](D83_RADIO.md#pairing-from-the-app) confirmed that
  `0x01` alone triggers the radio command `C1 01 04`.
- **`channel` passes through `0` while binding** and settles at `1`, so a
  transient `channel: 0` means "pairing in progress".
- **`0x67` stayed `FREE,STEREO` for the entire cycle** — paired, unpaired and
  re-paired. Third independent confirmation that `0x67` reports **DDMS**
  (Wi-Fi multi-room) state and says nothing about Kleernet pairing. Use
  `paired[]` from group 3 / `0x03` for that.

**Group 3 has now been swept end to end (`0x00`–`0xFF`) and is complete.** It is
a sparse namespace — everything above `0x58` is silent. The full map:

| Cmds | Meaning |
|---|---|
| `0x03` / `0x04` / `0x05` | multi-room state, **unpair by serial** |
| `0x06` / `0x07` / `0x08` | B100 gain, read `6` |
| `0x09` / `0x0A` / `0x0B` | B100 crossover code 0–100 (Bass Boost selects 14 or 70) |
| `0x0C` / `0x0D` / `0x0E` | B100 phase code 0–100 |
| `0x0F` | Check P100 (action, no reply) |
| `0x10` / `0x11` / `0x12` | Bass Boost, read `0` or `1` |
| `0x56` / `0x57` | Kleernet config (`D83Fre`, `DisAutoAux`). V44 has no `0x58` handler; set these with group 2 `0x9B` and `0x9E` |

`0x01` is also sent by the StudioART app (seen on the mirror) and never
answers: it starts Kleernet pairing (the controller writes `C1 01 04` to the
radio, see [D83 radio](D83_RADIO.md#what-the-a100-sends)).

So there is no hidden Kleernet RSSI/link-quality register to find — if that data
is exposed at all, it is inside the `paired[]` array or on the ATMEL MCU only.
`revox_cli.py <ip> kleernet` prints the four group 3 audio values. They
stayed constant across an A100-only unpair/re-pair cycle. The
[B100 test](#paired-b100-settings) identified both fields. Things that
plausibly exist but have not been found: Kleernet link quality/RSSI and
per-partner link stats. Radio TX power (register `0xCE`), the Kleernet
pairing exchange and partner positions are now in
[D83 radio](D83_RADIO.md).
Two ways to hunt:

```bash
revox_cli.py <ip> kleernet                       # everything known, in one report
revox_cli.py <ip> scan 3 0x00 0x40 --i-understand  # sweep for unknown replies
```

`scan` sends empty-payload gets and reports anything that answers. It is still a
probe of an undocumented MCU — prefer `watch` plus the StudioART app first,
which is risk-free.

> **An empty-payload SET writes `0`.** The first version of `scan` skipped only
> *known* sets, and a real run zeroed two undocumented group-3 settings
> (get `0x06` went `6`→`0`, get `0x10` went `1`→`0`). `scan` now **infers** sets
> from the triplet layout — the moment a probe of `N` answers with `N+1`, it
> marks `N+2` as a set and skips it — and aborts if a reply comes back numbered
> `N-1`, which means `N` was itself a set. `tests/test_scan.py` replays that
> exact device layout and asserts zero writes.

Also learned the hard way: **the speaker fans every reply out to all open
port-50007 connections.** A scan therefore sees Home Assistant's and the app's
poll replies interleaved with its own; only frames numbered `N` or `N+1` belong
to the probe. The same is true for any client — don't assume a frame you read
was a response to something you asked.

- **Numeric source ids** beyond `19` (Bluetooth), `25` (Analog IN), `1`
  (AirPlay session), `4` (Spotify Connect) and `31` (URL stream): the ids
  behind the Presets, iRadio, Podcasts, Server, TIDAL and Deezer tiles are
  unknown. Tap tiles in the app while
  running `watch` (look for mirrored `group=2 cmd=0x03` sets) and report back.
- Group 2 `0x30→0x31` returns `[]` on a speaker with no presets. Check it
  with populated presets.

Findings are best reported as an
[issue](https://github.com/JohnnyLeone/hass-studioart/issues) with the
`watch` output attached.
