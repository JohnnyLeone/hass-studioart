# Revox STUDIOART for Home Assistant

Control your **Revox STUDIOART A100 / S100** speakers from Home Assistant —
entirely on your local network, no cloud account needed.

Changes made in the StudioART app (or on the speaker itself) show up in Home
Assistant within a second, and everything you change in Home Assistant is
picked up by the app just as fast.

> **Already using AirPlay or Spotify Connect?** Keep using them — the speaker
> supports both natively. This integration adds what AirPlay can't do: standby,
> sound settings, multi-room channel assignment, switching to presets, Aux or
> Bluetooth, and battery / Wi-Fi status.

## Features

**Media player**

- Volume, mute, play/pause
- Next / previous track while AirPlay or Spotify is playing (the same as a
  sideways swipe across the speaker's Play/Pause key)
- Source selection: Presets 1–5, Bluetooth, Analog IN (AirPlay and Spotify
  show up automatically when a device connects)
- Now-playing info: track, artist, album, cover art and progress bar
- Play radio streams and URLs, browse Home Assistant's media library.
  The player shows **URL stream** when the speaker reports source 31.
- Text-to-speech announcements (see below)

**Sound & behaviour controls**

- Loudness (adaptive bass correction), Bass boost setting, Max volume limit
- B100 gain (−6 to +6 dB) and phase (0–180°) when a subwoofer is paired
- Aux-In trigger (auto-switch to Aux when a signal is present) and its high
  sensitivity option
- Auto power on, Power-on source, Switch L/R channel
- A100 standby timer with 15, 30, 45 and 60 minute presets and a countdown sensor
- Optional **Wake** and **Standby now** buttons for A100 controller V44, and
  turn on/off on the media player for the same controller

**Multi-room**

- Stereo / Left / Right channel assignment (as in the app's "Multi-room
  Speaker Setting")
- Kleernet wireless band selection
- Paired speaker info: name, volume, channel and battery of the partner speaker
- *Partner speaker paired* sensor, plus **Pair speaker** and **Unpair speaker**
  buttons — the partner's serial is read from the speaker, so there is nothing
  to look up or type. A paired B100 doesn't block **Unpair speaker**
- *Paired B100* sensor and **Unpair B100** button once a subwoofer is paired
- "Check P100" button for a wired P100 partner speaker

**Diagnostics**

- Battery level and charging status (for the speaker and its paired partner)
- Wi-Fi network, signal quality, measured signal strength in dBm and IP address
- LS9 firmware version and reported controller and Kleernet versions on the device card
- Optional last reported audio sample rate, multi-room mode and automatic
  firmware update settings

## Installation

### HACS (recommended)

[![Open your Home Assistant instance and open this repository inside the Home Assistant Community Store.](https://my.home-assistant.io/badges/hacs_repository.svg)](https://my.home-assistant.io/redirect/hacs_repository/?owner=JohnnyLeone&repository=hass-studioart&category=integration)

1. Click the badge above (or: HACS → three-dot menu → **Custom repositories** →
   add `https://github.com/JohnnyLeone/hass-studioart` with type **Integration**).
2. Download **Revox STUDIOART**.
3. Restart Home Assistant.

### Manual

1. Copy `custom_components/revox_studioart/` into your Home Assistant
   `config/custom_components/` directory (so that
   `config/custom_components/revox_studioart/manifest.json` exists).
2. Restart Home Assistant.

## Setup

Your speaker is usually **discovered automatically** — accept the notification
under **Settings → Devices & Services**.

To add it manually, click the badge:

[![Open your Home Assistant instance and start setting up the Revox STUDIOART integration.](https://my.home-assistant.io/badges/config_flow_start.svg)](https://my.home-assistant.io/redirect/config_flow_start/?domain=revox_studioart)

(or: **Settings → Devices & Services → Add Integration → "Revox STUDIOART"**)
and enter the speaker's IP address — you can find it in the StudioART app
under speaker settings. The integration identifies the speaker by its serial
number, so a changing DHCP address is handled automatically.

If the speaker moves to a new address that discovery does not pick up, use
**Reconfigure** in the integration's three-dot menu to enter the new IP — the
entry, its entities and their history are kept.

## Announcements & text-to-speech

The media player works directly with Home Assistant's TTS and media browser:

```yaml
service: tts.speak
target:
  entity_id: tts.google_translate
data:
  media_player_entity_id: media_player.studioart_a100
  message: "Dinner is ready!"
```

For this to work the speaker must be able to reach your Home Assistant URL
(**Settings → System → Network**). Playing an announcement interrupts the
current source like any other stream; there is no automatic pause/resume.

**With the Sendspin player** ([ls9-player](ls9-player/README.md#announcements-tts)):
while the speaker plays through its Sendspin player in Music Assistant, an
announcement sent to this media player goes to that Music Assistant player
instead, which mixes it over the music (lowered, then restored) without
stopping it. The integration finds that player by its device (manufacturer
Revox, a STUDIOART model and the speaker's name) and falls back to playing
the URL when there is no single match or Sendspin is not playing. Target
either this media player or the Music Assistant one, not both (an area or
device target reaches both).

## Standby timer

In Home Assistant, choose **Revox STUDIOART → Start standby timer**, select
your speaker and choose 15, 30, 45 or 60 minutes. The A100 runs the countdown.
Starting another timer replaces it. For automations, use the speaker's config
entry ID and the desired delay.

```yaml
action: revox_studioart.start_standby_timer
data:
  entry_id: "YOUR_CONFIG_ENTRY_ID"
  minutes: 30
```

**Standby timer remaining** shows the whole minutes the speaker reports.
A 60-minute timer starts at 59. Its `delay_minutes` attribute shows the
selected preset, or zero when off. Use **Cancel standby timer** to clear
the countdown and leave the speaker on.

```yaml
action: revox_studioart.cancel_standby_timer
data:
  entry_id: "YOUR_CONFIG_ENTRY_ID"
```

## Controller features and diagnostics

**Wi-Fi signal strength** shows a reading in dBm alongside the speaker's
existing quality label. A reading of −60 dBm is stronger than −70 dBm.
The integration requests a reading about once a minute while the sensor
is enabled. After two minutes without a fresh reading it shows unknown.

The following entities start disabled. Open the speaker in **Settings →
Devices & services → Revox STUDIOART**, expand the disabled entities and
enable the ones you want.

| Entity | What it does |
|---|---|
| Last reported audio sample rate | Shows the last output rate in Hz announced during this connection. It can remain unknown until a stream starts. |
| Multi-room mode | Reads the controller's stored mode flag. Use **Partner speaker paired** for Kleernet pairing status. |
| Automatic firmware updates | Reads the speaker's preference. This sensor never checks for or installs firmware. |
| Wake | Requests a wake-up while the speaker is reachable on the network. A powered-down network module cannot receive it. |
| Standby now | Requests immediate standby. Use **Start standby timer** for a delayed action. |

The two flags and two buttons require the V44 controller reporting MCU
type 1. A live test on an A100 pair confirmed both power actions. **Standby
now** paused AirPlay playback, muted both speakers and kept the speaker
reachable on the network. **Wake** unmuted, restored the volume and resumed
playback.

**Turn on and off.** With the V44 controller the media player also offers
turn on (wake) and turn off (standby now), so Music Assistant and
dashboards get a power control. The speaker never reports whether it is on:
the controller keeps that state to itself, and its standby flag stays set
even during playback ([details](docs/HARDWARE.md#power-actions-on-v44)). So
the on/off state is **assumed**: turn off shows the speaker as off until you
turn it on again or playback starts, and after a Home Assistant restart it
starts as on. A standby from the touch panel, the standby timer or the
inactivity timeout is not shown. Both commands are safe to repeat: wake does
nothing on a speaker that is on, standby nothing on one in standby. Turn on
sends a second wake four seconds later, because the controller ignores a
wake that arrives during its three-second switch into standby.

The dashboard shows one power toggle and one play/pause toggle, as for other
media players. The entity does not report `assumed_state`, because Home
Assistant would then split them into separate on, off, play and pause
buttons. All four actions stay available as services (`media_player.turn_on`,
`turn_off`, `media_play`, `media_pause`), and Music Assistant's power control
calls them directly. If the speaker went to standby on its own while it is
still shown as on, press the toggle twice (off, then on).

## The speaker's touch panel

The A100 has four round touch keys. The numbers 1–5 above them are lights,
not keys. They show the selected preset and, for two seconds after a volume
change, the volume level.

| Gesture | Action |
|---|---|
| Tap Play/Pause | Play or pause |
| Swipe sideways across Play/Pause | Left to right: next track. Right to left: previous track |
| Hold Play/Pause | Switch the speaker off |
| Tap + / − | Volume up or down. Hold to keep changing it, faster the longer you hold |
| Tap the music key | Next source (network, Bluetooth, Analog IN …) |
| Hold the music key | Step through the presets while the preset light blinks |
| Swipe sideways across the music key | Next or previous preset |

Double or triple taps do not skip tracks: taps closer than about 0.2 s count
as one. The media player's **Next / Previous** buttons do the same as the
swipe. They appear while AirPlay or Spotify is playing, the sources in which
the speaker passes the skip on to the playing app.

## Good to know
- **Battery while charging.** The speaker doesn't report a percentage while
  charging. The battery sensor then holds the last known level (marked with a
  charging icon and a `soc_is_last_known` attribute), and the separate
  *Battery charging* binary sensor carries the app's "Charging" status.
- **Battery "full".** On the adapter the speaker stops charging once the pack
  is full and reports it as full until the pack has dropped about 0.4 V. It
  then charges again. On battery the percentage is computed from the pack
  voltage. Below about 11 % the speaker switches to a low-battery state.
- **Battery standby.** The A100 V44 firmware can power down the speaker
  after about 15 minutes in standby on battery. Network wake may then
  be unavailable. The [ten-second sleep delay](docs/HARDWARE.md#power-actions-on-v44)
  applies after power-off. These timings come from firmware analysis.
- **Partner battery.** The paired speaker's battery level comes over the
  Kleernet radio, the same way the app gets it.
- **Kleernet wireless band.** *Automatic* lets the speaker choose: it moves
  the radio to 5.2 GHz when your Wi-Fi uses an upper 5 GHz channel (112 and
  above) and to 5.8 GHz otherwise. The fixed options force one band.
- **Loudness** adjusts bass at low volumes on the A100. **Bass boost setting**
  is now under Configuration and keeps its existing entity ID. On two
  A100s without a B100, the V44 controller stores and reports the setting.
  We found no path to the DSP and no clear bass change in the room test.
  The A100 has no bass or treble command.
  The Studioart app's tone controls belong to the S100. See
  [the A100 tests](docs/HARDWARE.md#a100-tone-and-bass-controls).
- On A100 V44, Home Assistant reads **Max volume limit** about once a
  minute and after changes. If the speaker doesn't report the limit or
  **Bass boost** setting, Home Assistant marks the saved value as assumed.
- **Paired B100.** Gain and Phase appear under Configuration when the
  main speaker reports a single B100. The *Paired B100* sensor (serial,
  version) and the **Unpair B100** button appear alongside them. The existing Bass boost switch
  changes its crossover. All three controls work through the main speaker
  while the subwoofer stays paired. [B100 test results](docs/HARDWARE.md#paired-b100-controls)
- **B100 crossover** is disabled by default. On A100 V44, enable this
  number on the main speaker. It shows the cutoff in hertz (40–200 Hz),
  and its `code` attribute shows the raw 0–100 value. Note the original
  value first. The B100 firmware computes f = round(40 Hz × 1.0162^code).
  The steps are uneven, so Home Assistant sends the nearest code and then
  shows the cutoff for the code reported by the A100. Check it again after
  reconnecting the B100 or changing Bass Boost. The A100 can restore its
  preset of 50 Hz (code 14) or 123 Hz (code 70). Avoid repeatedly writing
  the value in an automation because the B100 saves each write to flash.
  [B100 firmware](docs/HARDWARE.md#b100-firmware-v15) ·
  [Offline DSP simulator](docs/HARDWARE.md#b100-software-simulation) ·
  [Direct crossover test](docs/PROTOCOL.md#direct-b100-crossover)
- **Paired A100 settings.** A Kleernet-paired A100 client cannot be
  configured over the network while paired. To change its own settings: unpair
  (the **Unpair speaker** button, or the `revox_studioart.unpair_speaker`
  service), configure it directly, then pair again. Volume and channel stay
  managed through the main speaker.
- **Pairing happens over the radio.** *Unpair speaker* is a real network
  command and takes a few seconds to show up. *Pair speaker* only puts the
  speaker into pairing mode — the two speakers then find each other over
  Kleernet, so the partner may need putting into pairing mode as well, and
  it can take ten seconds or so before it reappears.
- **"Paired" means Kleernet, not Wi-Fi.** The *Partner speaker paired* sensor
  reflects the actual Kleernet bind. The `ddms_state` attribute of the
  *Multi-room speaker setting* select is the Wi-Fi multi-room state and stays
  `FREE` even with a partner bound.
- **Restart button** makes the speaker drop off the network for a short
  while; the integration shows it as unavailable until it reconnects.

- **Updates.** Changes arrive live over the speaker's event channel; a poll
  every 10 seconds fills in anything the push does not carry. Firmware
  version and speaker name on the device card follow along without a restart.

## Removing the integration

1. **Settings → Devices & Services → Revox STUDIOART** → three-dot menu of the
   speaker → **Delete**. Repeat for each speaker.
2. If you installed through HACS and no longer want it: HACS → **Revox
   STUDIOART** → three-dot menu → **Remove**, then restart Home Assistant.

Nothing is changed on the speaker itself.

## Troubleshooting

- **Speaker shows as unavailable.** Check that the speaker is reachable from
  the Home Assistant host (`ping <speaker-ip>`); the integration talks to TCP
  ports 50007 and 7777 directly, so VLAN/firewall rules between HA and the
  speaker must allow those.
- **Toggles in the StudioART app flicker briefly** while Home Assistant is
  polling. This is cosmetic (the app misrenders mirrored status reads — it
  does the same to other clients) and the integration polls the affected
  settings only once a minute to keep it rare.
- **Download diagnostics** from the device page (Settings → Devices &
  Services → the speaker → three-dot menu) when reporting an
  [issue](https://github.com/JohnnyLeone/hass-studioart/issues).

## For developers

The integration is built on a reverse-engineered protocol; the full wire
documentation — frame formats, command tables, event opcodes, and the list of
still-unmapped commands — lives in **[docs/PROTOCOL.md](docs/PROTOCOL.md)**.

For the A100 hardware findings, open firmware roadmap and a walkthrough of
the [Wireshark decoder](tools/studioart.lua), see [Speaker research](docs/HARDWARE.md).
The controller's boot and power states, its flash settings and the Kleernet
radio firmware have their own pages: [A100 boot](docs/A100_BOOT.md),
[A100 settings](docs/A100_SETTINGS.md) and [D83 radio](docs/D83_RADIO.md).
See [research progress](docs/PROGRESS.md) and the
[LS9 implementation and recovery plan](docs/LS9_USERSPACE.md).
The first target is a temporary player on stock Linux. Its Rust code
starts in [ls9-player](ls9-player/README.md). The
[controller replacement](docs/CONTROLLER_REQUIREMENTS.md) is deferred.

[`tools/revox_cli.py`](tools/revox_cli.py) is a dependency-free CLI that
speaks the same protocol, useful for testing a speaker without Home Assistant
and for mapping unknown commands:

```bash
python3 tools/revox_cli.py 192.168.42.163 status
```

The `revox_studioart.send_command` service exposes the raw ASCII and binary
command channels for experiments from within Home Assistant.

Two more research tools live in `tools/`:
[`host_link_log.py`](tools/host_link_log.py) reads the network module's own
log of its link to the controller (read-only, over telnet or SSH), and
[`ssclient`](tools/ssclient/README.md) is a small test client for the
speaker's audio-focus service. It takes the audio output the way AirPlay
does and is the groundwork for a native Sendspin player.

Tests come in two suites: `pytest` runs the protocol tests (no Home Assistant
needed), and `pytest tests_ha` runs the integration against a real Home
Assistant core (requires `pip install pytest-homeassistant-custom-component`).

## Disclaimer

This project is not affiliated with, endorsed by, or supported by Revox GmbH.
The protocol was reverse-engineered from local network traffic of the owner's
own speakers. Use at your own risk. "Revox" and "STUDIOART" are trademarks of
their respective owner.

## License

[MIT](LICENSE)
