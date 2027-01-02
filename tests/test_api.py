"""Unit tests for the wire protocol logic in api.py.

Everything here runs against crafted byte frames and JSON documents — no
speaker and no Home Assistant needed.
"""

from __future__ import annotations

import asyncio
import json
import socket
import time
from unittest.mock import AsyncMock, Mock, call

import pytest


def _client(api):
    return api.RevoxStudioArtClient("192.0.2.1")


# -- frame building ----------------------------------------------------------


def test_build_frame_layout(api):
    # [uint16 length][uint16 group][uint8 cmd][payload]
    assert api._build_frame(2, 0x37) == b"\x00\x03\x00\x02\x37"
    assert api._build_frame(2, 0x2A, b"\x28") == b"\x00\x04\x00\x02\x2a\x28"
    assert api._build_frame(3, 0x03) == b"\x00\x03\x00\x03\x03"


def test_build_event_frame_layout(api):
    # [00 00 VV][OP][00 00 00 00][uint16 len LE][payload]
    frame = api._build_event_frame(0x03)
    assert frame == b"\x00\x00\x02\x03\x00\x00\x00\x00\x00\x00"
    frame = api._build_event_frame(0x6A, b"SETLEFT")
    assert frame[:4] == b"\x00\x00\x02\x6a"
    assert frame[8:10] == b"\x07\x00"  # little-endian length
    assert frame[10:] == b"SETLEFT"
    # the legacy volume query uses protocol version 0x01
    assert api._build_event_frame(0x40, version=0x01)[2] == 0x01


def test_read_frame_roundtrip(api):
    async def run():
        reader = asyncio.StreamReader()
        reader.feed_data(api._build_frame(2, 0x38, b'{"Name":"X"}'))
        return await api.RevoxStudioArtClient._read_frame(reader)

    group, cmd, payload = asyncio.run(run())
    assert (group, cmd) == (2, 0x38)
    assert json.loads(payload) == {"Name": "X"}


def test_read_event_frame_roundtrip(api):
    async def run():
        reader = asyncio.StreamReader()
        # speaker -> client: [00 00 VV][op16 BE][ST][crc16][len16 BE][payload]
        payload = b"19"
        reader.feed_data(
            bytes([0x00, 0x00, 0x02, 0x00, 0x0A, 0x01, 0x00, 0x00])
            + len(payload).to_bytes(2, "big")
            + payload
        )
        return await api.RevoxStudioArtClient._read_event_frame(reader)

    op, status, payload = asyncio.run(run())
    assert (op, status, payload) == (0x0A, 0x01, b"19")


def test_luci_checksum_includes_payload(api):
    async def read():
        reader = asyncio.StreamReader()
        header = bytes.fromhex("0000010097019d890003")
        reader.feed_data(header + b"-67" + header + b"-68")
        assert await api.RevoxStudioArtClient._read_event_frame(reader) == (
            0x97,
            1,
            b"-67",
        )
        with pytest.raises(api.RevoxError, match="checksum"):
            await api.RevoxStudioArtClient._read_event_frame(reader)

    asyncio.run(read())


def test_luci_two_byte_ids(api, cli):
    """The empty Cast notification seen in playback captures is distinct from 0xEE."""
    frames = bytes.fromhex("00000201ee0130910000 00000200ee0100000000")
    expected = [(0x01EE, 1, b""), (0xEE, 1, b"")]

    async def read_both():
        reader = asyncio.StreamReader()
        reader.feed_data(frames)
        reader.feed_eof()
        return [
            await api.RevoxStudioArtClient._read_event_frame(reader) for _ in range(2)
        ]

    assert asyncio.run(read_both()) == expected
    sender, receiver = socket.socketpair()
    with sender, receiver:
        sender.sendall(frames)
        sender.shutdown(socket.SHUT_WR)
        assert [cli.read_event_frame(receiver) for _ in range(2)] == expected
    client = _client(api)
    assert client._parse_event(0x01EE, b"") == {"_activity": True}
    assert client._parse_event(0xEE, b"") == {}
    assert client._parse_event(0x0140, b"99") == {}


# -- battery encoding --------------------------------------------------------


def test_parse_battery(api):
    assert api.parse_battery(None) == (None, None)
    assert api.parse_battery(42) == (42, False)
    assert api.parse_battery(0) == (0, False)
    assert api.parse_battery(254) == (None, True)  # charging, SoC unknown
    assert api.parse_battery(255) == (100, False)  # full / on mains


# -- push event parsing ------------------------------------------------------


def test_parse_event_source_pushes(api):
    client = _client(api)
    assert client._parse_event(0x0A, b"19") == {"source": 19, "_activity": True}
    assert client._parse_event(0x32, b"25") == {"source": 25, "_activity": True}
    assert client._parse_event(0x46, b"SPEAKER_ACTIVE,25") == {
        "source": 25,
        "_activity": True,
    }


def test_parse_event_play_state_enum(api):
    # push enum: 0 = playing/active, 2 = paused (differs from the JSON!)
    client = _client(api)
    assert client._parse_event(0x33, b"0") == {"play_state": 1, "_activity": True}
    assert client._parse_event(0x33, b"2") == {"play_state": 2, "_activity": True}
    assert client._parse_event(0x33, b"1") == {"_activity": True}


def test_parse_event_volume(api):
    client = _client(api)
    assert client._parse_event(0x40, b"55") == {"volume": 55, "_activity": True}


def test_parse_event_channel_status_is_ddms_not_kleernet(api):
    """0x67 reports DDMS (Wi-Fi multi-room) state, never Kleernet pairing.

    A packet capture of a full unpair/re-pair cycle showed this stuck at "FREE"
    while paired[] correctly went [Buero2] -> [] -> [Buero2].
    """
    client = _client(api)
    partial = client._parse_event(0x67, b"FREE,STEREO,RevoxA10028C65AHN")
    assert partial["ddms_state"] == "FREE"
    assert partial["channel"] == "STEREO"
    assert "pair_state" not in partial


def test_parse_event_position_is_instant_play_signal(api):
    client = _client(api)
    # first position tick while not playing -> instant "playing"
    assert client._parse_event(0x31, b"12345") == {"play_state": 1, "_activity": True}
    assert client._media_position[0] == 12345
    # subsequent ticks are cached silently (no state churn per second)
    assert client._parse_event(0x31, b"13345") == {}


def test_parse_playview(api):
    client = _client(api)
    payload = json.dumps(
        {
            "Window CONTENTS": {
                "TrackName": "Track",
                "Artist": "Artist",
                "Album": "Album",
                "CoverArtUrl": "http://cover",
                "TotalTime": 123000,
                "Current Source": 4,
                "PlayState": 0,
            }
        }
    ).encode()
    partial = client._parse_event(0x2A, payload)
    assert partial["media_title"] == "Track"
    assert partial["media_artist"] == "Artist"
    assert partial["media_album"] == "Album"
    assert partial["media_image_url"] == "http://cover"
    assert partial["media_duration_ms"] == 123000
    assert partial["source"] == 4
    assert partial["play_state"] == 1  # push enum: 0 = playing


def test_parse_playview_empty_fields_become_none(api):
    client = _client(api)
    payload = json.dumps(
        {"Window CONTENTS": {"TrackName": "", "Artist": "", "PlayState": 2}}
    ).encode()
    partial = client._parse_event(0x2D, payload)
    assert partial["media_title"] is None
    assert partial["media_artist"] is None
    assert partial["play_state"] == 2


# -- mirror channel ----------------------------------------------------------


def test_mirror_wraps_binary_set_frames(api):
    client = _client(api)
    # payload of an 0x70 push is a complete control frame: [len][group][cmd][data]
    volume_set = api._build_frame(*api.SET_VOLUME, bytes([40]))
    assert client._parse_event(0x70, volume_set) == {
        "volume": 40,
        "_activity": True,
    }


def test_mirror_aux_trigger_is_inverted(api):
    client = _client(api)
    # the wire command is "disable auto aux": 1 = trigger OFF
    frame = api._build_frame(*api.SET_DIS_AUTO_AUX, bytes([1]))
    partial = client._parse_event(0x70, frame)
    assert partial["aux_trigger"] is False
    assert partial["dis_auto_aux"] is True


def test_mirror_get_frames_are_ignored(api):
    """The mirror echoes every client's gets — our own polls included.

    Flagging them as activity made each poll schedule the next one, so the
    integration polled every ~2 s instead of every 10 s (seen in every
    capture: each poll's gets come back on the 7777 subscription).
    """
    client = _client(api)
    for group, cmd in ((2, 0x37), (2, 0x3C), (3, 0x03), (3, 0x56), (2, 0x8D)):
        assert client._parse_event(0x70, api._build_frame(group, cmd)) == {}


def test_dispatch_event_syncs_toggle_cache(api):
    client = _client(api)
    frame = api._build_frame(*api.SET_LOUDNESS, bytes([1]))
    client._dispatch_event(0x70, 0, frame)
    assert client._toggle_cache["loudness"] is True


def test_b100_targeted_writes_and_state(api):
    client = _client(api)
    client._oneshot = AsyncMock()
    sub = {"type": "B100", "ID": "TESTSUB01", "gain": 6, "phase": 0, "boost": 1}
    speaker = {"type": "A100", "ID": "OTHER"}
    client._toggle_cache["bass_boost"] = False
    state = client._state_from_polls({}, {}, {"paired": [speaker, sub]}, {}, {})
    assert state.b100 == sub and state.bass_boost is True
    assert state.kleernet_partner is None
    for key, cmd, raw in (("gain", 8, 4), ("phase", 14, 25), ("boost", 18, 1)):
        asyncio.run(client.set_b100(state, key, raw))
        body = b'{"ID":"TESTSUB01","value":' + str(raw).encode() + b"}"
        frame = api._build_frame(3, cmd, body)
        client._oneshot.assert_awaited_with(frame, read_ack_frame=True)
        assert client._parse_event(0x70, frame) == {"_activity": True}
    assert "bass_boost" not in client._toggle_cache
    for key, raw in (("gain", 13), ("phase", -1), ("boost", 2), ("cross", 14)):
        with pytest.raises(api.RevoxError):
            asyncio.run(client.set_b100(state, key, raw))
    for paired in ([speaker], [sub, sub], [{"type": "B100"}]):
        state = api.RevoxState(paired=paired)
        with pytest.raises(api.RevoxError):
            asyncio.run(client.set_b100(state, "gain", 6))
    assert client._oneshot.await_count == 3


def test_b100_crossover_hz_matches_firmware_formula(api):
    b100_crossover_code, b100_crossover_hz = (
        api.b100_crossover_code,
        api.b100_crossover_hz,
    )
    expected = {0: 40, 10: 47, 14: 50, 25: 60, 42: 79, 50: 89, 70: 123, 100: 200}
    assert {code: b100_crossover_hz(code) for code in expected} == expected
    hz = [b100_crossover_hz(code) for code in range(101)]
    assert hz == sorted(hz)
    for code in range(101):
        # Each code's own frequency selects it again, or a lower code that
        # rounds to the same hertz.
        back = b100_crossover_code(hz[code])
        assert back <= code and hz[back] == hz[code]
    assert b100_crossover_code(10) == 0
    assert b100_crossover_code(500) == 100
    assert b100_crossover_code(199) == 100


def test_direct_crossover_uses_raw_v44_codes(api):
    client = _client(api)
    client._oneshot = AsyncMock()
    state = api.RevoxState(
        mcu_type=1,
        firmware_controller="V44",
        paired=[{"type": "B100", "ID": "TESTSUB01", "cross": 14, "boost": 0}],
    )
    for raw in (0, 15, 42, 14, 100):
        asyncio.run(client.set_b100(state, "cross", raw))
        payload = b'{"ID":"TESTSUB01","value":%d}' % raw
        client._oneshot.assert_awaited_with(
            api._build_frame(3, 0x0B, payload), read_ack_frame=True
        )
    for invalid in (-1, 101, 42.5, True):
        with pytest.raises(api.RevoxError):
            asyncio.run(client.set_b100(state, "cross", invalid))
    assert client._oneshot.await_count == 5


def test_bass_boost_round_trip(api):
    client = _client(api)
    client._oneshot = AsyncMock()
    client._optional_byte = AsyncMock(return_value=0)
    client._optional_json = AsyncMock(
        side_effect=[{"value": n, "ID": ""} for n in (0, 1, 0, 1)]
    )

    async def poll():
        await client._maybe_poll_toggles(None, None)
        client._optional_json.assert_awaited_with(None, None, (3, 0x10, 0x11))
        return client._state_from_polls({}, {}, {}, {}, {}).bass_boost

    async def exercise():
        assert await poll() is False
        assert await poll() is False
        assert client._optional_json.await_count == 1
        for on in (True, False):
            await client.set_bass_boost(on)
            client._oneshot.assert_awaited_with(
                f"cmd bassboost {int(on)}\r\n".encode(), read_ascii_reply=False
            )
            assert await poll() is on
        client._dispatch_event(0x70, 0, b"cmd bassboost 1\r\n")
        assert await poll() is True
        assert client._optional_byte.await_count == 2

    asyncio.run(exercise())


@pytest.mark.parametrize("reply", [{}, {"value": 2}, {"value": "0"}])
def test_unknown_bass_boost_readback(api, reply):
    client = _client(api)
    client._optional_byte = AsyncMock(return_value=0)
    client._optional_json = AsyncMock(return_value=reply)
    asyncio.run(client._maybe_poll_toggles(None, None))
    assert client._state_from_polls({}, {}, {}, {}, {}).bass_boost is None


# -- poll parsing and push overlay ------------------------------------------

DEV = {
    "Name": "Wohnzimmer",
    "IP": "192.0.2.1",
    "MAC": "aa:bb:cc:dd:ee:ff",
    "SN": "SDHD17496",
    "SSID": "mynet",
    "RSSI": 2,
    "LS9": "V3957",
    "Kleernet": "V1",
    "Controler": "V44",
    "Battery": 254,
    "STBY": 1,
    "volume": 22,
    "Brightness": 50,
    "AutoPowerOn": 1,
    "PowerOnSrc": 0,
}
PLAY = {"source": 19, "state": 1, "volume": 22, "title": "", "albumUrl": ""}
MULTI = {
    "state": 2,
    "LRreverse": 0,
    "paired": [{"type": "A100", "name": "Partner", "battery": 255}],
}
KLEER = {"D83Fre": 0, "DisAutoAux": 1}
TIMER = {"timersty": 1, "delay": 15, "remain": 14}


def test_state_from_polls(api):
    client = _client(api)
    st = client._state_from_polls(DEV, PLAY, MULTI, KLEER, TIMER)
    assert st.name == "Wohnzimmer"
    assert st.serial == "SDHD17496"
    assert (st.battery, st.battery_charging) == (None, True)  # byte 254
    assert st.standby is True
    assert st.volume == 22
    assert st.source == 19
    assert st.play_state == 1
    assert st.media_title is None  # empty string -> None
    assert st.lr_reverse is False
    assert st.paired[0]["name"] == "Partner"
    assert st.kleernet_band == 0
    assert st.dis_auto_aux is True
    assert st.aux_trigger is False  # inverse of DisAutoAux
    assert st.standby_timer == 15
    assert st.standby_remaining == 14
    assert st.available


def test_standby_timer_off_unknown_and_last_minute(api):
    client = _client(api)
    for timer, expected in (
        ({"timersty": 0}, (0, 0)),
        ({}, (None, None)),
        ({"timersty": 1}, (None, None)),
        ({"timersty": 1, "delay": 60, "remain": 0}, (60, 0)),
    ):
        state = client._state_from_polls(DEV, PLAY, MULTI, KLEER, timer)
        assert (state.standby_timer, state.standby_remaining) == expected


def test_standby_timer_matches_app_frames(api):
    client = _client(api)
    client._oneshot = AsyncMock()
    for minutes, frame in (
        (15, "000500028f000f"),
        (30, "000500028f001e"),
        (45, "000500028f002d"),
        (60, "000500028f003c"),
    ):
        asyncio.run(client.start_standby_timer(minutes))
        client._oneshot.assert_awaited_with(bytes.fromhex(frame), read_ack_frame=True)
    with pytest.raises(ValueError):
        asyncio.run(client.start_standby_timer(0))
    assert client._oneshot.await_count == 4


def test_cancel_standby_timer_matches_app_frame(api):
    client = _client(api)
    client._oneshot = AsyncMock()
    asyncio.run(client.cancel_standby_timer())
    client._oneshot.assert_awaited_once_with(
        bytes.fromhex("000500028fffff"), read_ack_frame=True
    )


def test_max_volume_readback_and_mirror(api):
    client = _client(api)
    writer = Mock(drain=AsyncMock())
    enabled = frozenset({"maxvolume"})
    callback = Mock()
    client._event_callback = callback

    async def poll(reader, keys=enabled, mcu=1):
        state = client._state_from_polls({**DEV, "mcuType": mcu}, {}, {}, {}, {})
        await client._read_diagnostics(reader, writer, state, keys)
        return state.max_volume

    async def exercise():
        reader = asyncio.StreamReader()
        reader.feed_data(api._build_frame(2, 0x38, b"{}"))
        for value in (
            b"[]",
            b'{"cmd":"get volume:44 OK"}',
            b'{"cmd":"Volume max get:100 OK\\r\\n"}',
        ):
            reader.feed_data(api._build_frame(255, 255, value))
        assert await poll(reader, frozenset()) is None
        assert await poll(reader, mcu=2) is None
        writer.write.assert_not_called()
        assert await poll(reader) == 100
        client._dispatch_event(0x70, 0, b"cmd maxvolume\r\n")
        callback.assert_not_called()
        assert await poll(reader) == 100
        writer.write.assert_called_once_with(b"cmd maxvolume\r\n")
        client._dispatch_event(0x70, 0, b"cmd maxvolume 40\r\n")
        callback.assert_called_once_with({"_activity": True})
        reader.feed_data(api._build_frame(255, 255, b'{"cmd":"Volume max get:40 OK"}'))
        assert await poll(reader) == 40
        client.async_send_cmd = AsyncMock()
        await client.set_max_volume(65)
        client.async_send_cmd.assert_awaited_once_with("maxvolume 65")
        reader.feed_data(api._build_frame(255, 255, b'{"cmd":"Volume max get:101 OK"}'))
        assert await poll(reader) is None
        reader.feed_eof()
        assert await client._read_max_volume(reader, writer) is None

    asyncio.run(exercise())


def test_watch_keys_only_reads_playback(api, cli, monkeypatch, capsys):
    listener, speaker = socket.socketpair()
    with listener, speaker:
        monkeypatch.setattr(cli.socket, "create_connection", lambda *a, **k: listener)
        for group, cmd, payload in (
            (2, 0x3D, b'{"source":31,"state":1,"url":"PRIVATE"}'),
            (3, 0x3E, b"PRIVATE"),
            (2, 0x3F, b""),
            (2, 0x3E, b"PRIVATE"),
            (2, 0x3E, b""),
        ):
            speaker.sendall(api._build_frame(group, cmd, payload))
        speaker.shutdown(socket.SHUT_WR)
        cli.watch_keys("192.0.2.1")
        assert speaker.recv(1024) == api._build_frame(2, 0x3C)
        assert speaker.recv(1024) == b""
    output = capsys.readouterr().out
    assert "source=31 state=1" in output
    assert output.count("G2 0x3E") == output.count("G2 0x3F") == 1
    assert "PRIVATE" not in output


def test_controller_power_buttons_use_distinct_actions(api):
    client = _client(api)
    client._oneshot = AsyncMock()
    asyncio.run(client.wake())
    asyncio.run(client.standby_now())
    asyncio.run(client.restart())
    assert client._oneshot.await_args_list == [
        call(bytes.fromhex("0003000233")),
        call(bytes.fromhex("000400024d00"), read_ack_frame=True),
        call(bytes.fromhex("000400024d02"), read_ack_frame=True),
    ]


def test_diagnostics_only_read_enabled_flags_on_supported_controller(api):
    client = _client(api)
    client._optional_byte = AsyncMock(side_effect=[0, 1, 2, None])
    enabled = frozenset({"auto_firmware_updates", "multiroom_mode"})

    async def poll(keys=enabled, mcu=1):
        state = client._state_from_polls({**DEV, "mcuType": mcu}, {}, {}, {}, {})
        await client._read_diagnostics(None, None, state, keys)
        return state.auto_firmware_updates, state.multiroom_mode

    async def run():
        assert await poll(frozenset()) == (None, None)
        assert await poll(mcu=2) == (None, None)
        client._optional_byte.assert_not_awaited()
        assert await poll() == (False, True)
        assert await poll() == (False, True)
        assert client._optional_byte.await_args_list == [
            call(None, None, (2, 0x44, 0x45)),
            call(None, None, (2, 0x47, 0x48)),
        ]
        client._dispatch_event(0x70, 0, api._build_frame(2, 0x49, b"\x00"))
        assert await poll() == (False, None)
        client._diagnostic_due["auto_firmware_updates"] = 0
        assert await poll(frozenset({"auto_firmware_updates"})) == (None, None)

    asyncio.run(run())


def test_wifi_strength_is_separate_from_quality_and_expires(api):
    client = _client(api)
    event = Mock(drain=AsyncMock())
    client._event_writer = event
    callback = Mock()
    client._event_callback = callback

    async def poll(enabled=True):
        st = client._state_from_polls(DEV, {}, {}, {}, {})
        keys = frozenset({"wifi_signal_dbm"}) if enabled else frozenset()
        await client._read_diagnostics(None, None, st, keys)
        assert st.rssi == 2
        return st.wifi_signal_dbm

    async def run():
        assert await poll(False) is None
        event.write.assert_not_called()
        assert await poll() is None
        for invalid in (b"", b"3", b"-999", b"-0", b"-67dBm"):
            client._dispatch_event(0x97, 1, invalid)
        client._dispatch_event(0x97, 2, b"-10")
        callback.assert_not_called()
        client._dispatch_event(0x97, 1, b"-67")
        callback.assert_called_once_with({"wifi_signal_dbm": -67})
        assert await poll() == -67
        event.write.assert_called_once_with(bytes.fromhex("00000197000000000000"))
        client._wifi_signal = (-67, time.monotonic() - 130)
        assert await poll() is None

    asyncio.run(run())


def test_sample_rate_and_mirrored_bass_setting(api):
    client = _client(api)
    client._dispatch_event(0xE6, 0, b"48000")
    client._dispatch_event(0xE6, 0, b"invalid")
    state = api.RevoxState()
    client._overlay_pushed_values(state)
    assert state.last_sample_rate == 48000
    client._toggle_cache["bass_boost"] = False
    client._dispatch_event(0x70, 0, api._build_frame(3, 0x12, b"\x01"))
    assert "bass_boost" not in client._toggle_cache


def test_overlay_fresh_volume_push_wins(api):
    client = _client(api)
    st = client._state_from_polls(DEV, PLAY, MULTI, KLEER, TIMER)
    client._volume_push = (55, time.monotonic())
    client._overlay_pushed_values(st)
    assert st.volume == 55


def test_overlay_stale_volume_push_ignored(api):
    client = _client(api)
    st = client._state_from_polls(DEV, PLAY, MULTI, KLEER, TIMER)
    client._volume_push = (55, time.monotonic() - 10.0)
    client._overlay_pushed_values(st)
    assert st.volume == 22


def test_overlay_holds_paused_over_lagging_json(api):
    client = _client(api)
    # JSON still reports "playing" right after the paused push
    st = client._state_from_polls(DEV, PLAY, MULTI, KLEER, TIMER)
    client._play_state_push = (2, time.monotonic())
    client._overlay_pushed_values(st)
    assert st.play_state == 2


def test_overlay_json_playing_beats_old_paused_push(api):
    client = _client(api)
    st = client._state_from_polls(DEV, PLAY, MULTI, KLEER, TIMER)
    client._play_state_push = (2, time.monotonic() - 5.0)  # older than 3 s
    client._overlay_pushed_values(st)
    assert st.play_state == 1


def test_overlay_carries_push_only_values(api):
    client = _client(api)
    client._push_cache = {
        "channel": "STEREO",
        "ddms_state": "FREE",
        "media_artist": "Artist",
    }
    st = client._state_from_polls(DEV, PLAY, MULTI, KLEER, TIMER)
    client._overlay_pushed_values(st)
    assert st.channel == "STEREO"
    assert st.ddms_state == "FREE"
    assert st.media_artist == "Artist"


# -- state merging -----------------------------------------------------------


def test_merge_state_applies_fields(api):
    st = api.RevoxState(volume=10, source=19)
    merged = api.merge_state(st, {"volume": 30, "_activity": True})
    assert merged is not st
    assert merged.volume == 30
    assert merged.source == 19  # untouched fields survive


def test_url_stream_survives_luci_radio_source(api):
    client = _client(api)
    state = api.RevoxState(source=31)
    for op in (0x0A, 0x32):
        push = client._parse_event(op, b"17")
        assert push["_activity"]
        assert api.merge_state(state, push) is state
    payload = b'{"Window CONTENTS":{"Current Source":17,"PlayState":0}}'
    merged = api.merge_state(state, client._parse_event(0x2A, payload))
    assert merged.source == 31 and merged.play_state == 1
    assert api.merge_state(merged, {"source": 4}).source == 4


def test_merge_state_noop_returns_same_object(api):
    st = api.RevoxState(volume=10)
    assert api.merge_state(st, {"_activity": True}) is st


def test_state_available(api):
    assert not api.RevoxState().available
    assert api.RevoxState(name="X").available
    assert api.RevoxState(volume=1).available


def test_unpair_speaker_frame(api):
    """group 3 / 0x05 + partner serial = UNPAIR (packet-capture verified).

    Do not rename this to "pair": a capture of the app's unpair/re-pair flow
    showed this command emptying paired[] ~4 s later, while the subsequent
    re-pair produced no port-50007 traffic at all.
    """
    frame = api._build_frame(*api.SET_UNPAIR_SPEAKER, b"SAAD11958")
    # [len u16][group u16][cmd u8][payload]
    assert frame[0:2] == b"\x00\x0c"  # 2 + 1 + 9
    assert frame[2:4] == b"\x00\x03"  # group 3
    assert frame[4] == 0x05
    assert frame[5:] == b"SAAD11958"


def test_kleernet_pair_mode_frame(api):
    """group 3 / 0x01, empty payload, no reply."""
    frame = api._build_frame(*api.CMD_KLEERNET_PAIR_MODE)
    assert frame == b"\x00\x03\x00\x03\x01"


def test_mirrored_pair_set_is_not_misparsed(api):
    """data[0] is 'S' (0x53) — must not be read as a single-byte value."""
    out = api.RevoxStudioArtClient._parse_mirrored_set(3, 0x05, b"SAAD11958")
    assert out == {"_activity": True}
    assert "kleernet_band" not in out and "source" not in out


# -- Kleernet pairing (paired[] is authoritative, not event 0x67) ------------


def _paired(**over):
    entry = {
        "type": "A100",
        "name": "Buero2",
        "ID": "SAAD11958",
        "volume": 12,
        "channel": 1,
        "battery": 255,
    }
    entry.update(over)
    return entry


def test_kleernet_paired_reflects_paired_array(api):
    assert api.RevoxState(paired=[_paired()]).kleernet_paired is True
    assert api.RevoxState(paired=[]).kleernet_paired is False


def test_kleernet_partner_serial_is_the_unpair_payload(api):
    st = api.RevoxState(paired=[_paired()])
    assert st.kleernet_partner_serial == "SAAD11958"
    assert api.RevoxState(paired=[]).kleernet_partner_serial is None
    # an empty ID must not be offered as a serial
    assert api.RevoxState(paired=[_paired(ID="")]).kleernet_partner_serial is None


def test_kleernet_pairing_in_progress_is_channel_zero(api):
    """The capture showed channel pass through 0 while a bind settles."""
    assert api.RevoxState(paired=[_paired(channel=0)]).kleernet_pairing is True
    assert api.RevoxState(paired=[_paired(channel=1)]).kleernet_pairing is False
    assert api.RevoxState(paired=[]).kleernet_pairing is False


def test_ddms_state_does_not_imply_kleernet_pairing(api):
    """The exact situation from the capture: DDMS FREE while a partner is bound."""
    st = api.RevoxState(paired=[_paired()], ddms_state="FREE")
    assert st.ddms_state == "FREE"
    assert st.kleernet_paired is True


def test_kleernet_partner_serial_is_read_from_the_device(api):
    """Nothing about unpairing is configured: the serial comes from paired[].

    This is what makes the Unpair button work on anyone's speaker without
    them knowing or typing a serial number.
    """
    st = api.RevoxState(paired=[_paired(ID="SXYZ99999", name="Kitchen")])
    assert st.kleernet_partner_serial == "SXYZ99999"
    assert st.kleernet_partner["name"] == "Kitchen"


def test_kleernet_partners_filters_unusable_entries(api):
    """Entries without an ID cannot be unpaired, so they must not count."""
    st = api.RevoxState(paired=[_paired(), _paired(ID="", name="ghost")])
    assert [p["ID"] for p in st.kleernet_partners] == ["SAAD11958"]
    assert st.kleernet_paired is True
    # exactly one *usable* partner, so it is still unambiguous
    assert st.kleernet_partner_serial == "SAAD11958"


def test_kleernet_partner_is_none_when_ambiguous(api):
    """Several partners: nothing may act without being told which one."""
    st = api.RevoxState(paired=[_paired(), _paired(ID="SBBB22222")])
    assert st.kleernet_paired is True
    assert st.kleernet_partner is None
    assert st.kleernet_partner_serial is None
    assert len(st.kleernet_partners) == 2


def test_kleernet_pairing_checks_every_partner(api):
    st = api.RevoxState(paired=[_paired(channel=1), _paired(ID="SB", channel=0)])
    assert st.kleernet_pairing is True


# -- reply matching on the shared control port -------------------------------


class _NullWriter:
    def write(self, data):
        pass

    async def drain(self):
        pass


def test_request_skips_other_clients_replies(api):
    """Replies are fanned out to every connection, so a busy app can put any
    number of foreign frames ahead of ours — and a group-2 frame with the
    right cmd number must not be mistaken for a group-3 reply."""

    async def run():
        reader = asyncio.StreamReader()
        for _ in range(20):
            reader.feed_data(api._build_frame(2, 0x3D, b'{"state":1}'))
        reader.feed_data(api._build_frame(2, 0x04, b"wrong group"))
        reader.feed_data(api._build_frame(3, 0x04, b'{"paired":[]}'))
        return await _client(api)._request(reader, _NullWriter(), 3, 0x03, 0x04)

    assert json.loads(asyncio.run(run())) == {"paired": []}


def test_request_times_out_as_revox_error(api, monkeypatch):
    monkeypatch.setattr(api, "_REPLY_TIMEOUT", 0.05)

    async def run():
        reader = asyncio.StreamReader()
        reader.feed_data(api._build_frame(2, 0x3D, b"{}"))  # never our reply
        await _client(api)._request(reader, _NullWriter(), 2, 0x37, 0x38)

    try:
        asyncio.run(run())
    except api.RevoxError as err:
        assert "0x38" in str(err)
    else:
        raise AssertionError("expected RevoxError")


def test_mirror_table_covers_every_single_byte_setting(api):
    client = _client(api)
    cases = {
        api.SET_SOURCE: ("source", 25, 25),
        api.SET_LOUDNESS: ("loudness", 1, True),
        api.SET_AUX_HIGH_SENS: ("aux_high_sensitivity", 0, False),
        api.SET_AUTO_POWER_ON: ("auto_power_on", 1, True),
        api.SET_LR_SWAP: ("lr_reverse", 1, True),
        api.SET_POWER_ON_SOURCE: ("power_on_source", 7, 7),
        api.SET_KLEERNET_BAND: ("kleernet_band", 3, 3),
    }
    for (group, cmd), (field, raw, expected) in cases.items():
        frame = api._build_frame(group, cmd, bytes([raw]))
        assert client._parse_event(0x70, frame) == {
            field: expected,
            "_activity": True,
        }


def test_primary_partner_is_first_entry_even_without_serial(api):
    assert api.RevoxState().primary_partner is None
    st = api.RevoxState(paired=[_paired(ID="", name="ghost"), _paired()])
    assert st.primary_partner["name"] == "ghost"


# -- findings from re-analysing the packet captures (2026-10-06) -------------


def test_channel_status_is_activity_only_when_it_changes(api):
    """0x67 follows every group 3 / 0x03 get within ~0.1 s (161/161 times in
    the captures), so an unchanged repeat must not trigger a refresh."""
    client = _client(api)
    payload = b"FREE,STEREO,RevoxA10028C65AHN"
    client._dispatch_event(0x67, 0, payload)  # first sighting: new information
    repeat = client._parse_event(0x67, payload)
    assert repeat == {"ddms_state": "FREE", "channel": "STEREO"}
    changed = client._parse_event(0x67, b"FREE,LEFT,RevoxA10028C65AHN")
    assert changed["_activity"] is True
    assert changed["channel"] == "LEFT"


def test_transient_source_zero_push_is_ignored(api):
    """op 0x32 "0" precedes the real id on a source switch / AirPlay start;
    the playback JSON never reports source 0."""
    client = _client(api)
    assert client._parse_event(0x32, b"0") == {}
    assert client._parse_event(0x0A, b"0") == {}
    assert client._parse_event(0x32, b"1") == {"source": 1, "_activity": True}


def test_merge_state_unchanged_values_return_same_object(api):
    st = api.RevoxState(volume=10, channel="STEREO")
    assert api.merge_state(st, {"volume": 10, "channel": "STEREO"}) is st


def _luci_frame(op: int, payload: bytes, *, good_crc: bool = True) -> bytes:
    import binascii

    head = bytes([0x00, 0x00, 0x02]) + op.to_bytes(2, "big") + b"\x00"
    length = len(payload).to_bytes(2, "big")
    crc = binascii.crc_hqx(head + length + payload, 0)
    if not good_crc:
        crc ^= 0xFFFF
    return head + crc.to_bytes(2, "big") + length + payload


def test_checksum_error_is_a_skippable_revox_error(api):
    async def read():
        reader = asyncio.StreamReader()
        reader.feed_data(_luci_frame(0x97, b"-67", good_crc=False))
        reader.feed_data(_luci_frame(0x97, b"-68"))
        with pytest.raises(api._EventChecksum):
            await api.RevoxStudioArtClient._read_event_frame(reader)
        # the bad frame was consumed in full, so the next one reads cleanly
        return await api.RevoxStudioArtClient._read_event_frame(reader)

    assert asyncio.run(read()) == (0x97, 0, b"-68")
    assert issubclass(api._EventChecksum, api.RevoxError)


def test_out_of_sync_header_is_not_skipped(api):
    async def read():
        reader = asyncio.StreamReader()
        reader.feed_data(b"\x01\x02" + _luci_frame(0x97, b"-67")[2:])
        await api.RevoxStudioArtClient._read_event_frame(reader)

    with pytest.raises(api.RevoxError, match="out of sync") as err:
        asyncio.run(read())
    assert not isinstance(err.value, api._EventChecksum)


def test_event_loop_skips_a_single_bad_frame(api):
    client = _client(api)
    dispatched = []
    client._close = AsyncMock()
    client._dispatch_event = lambda op, status, payload: dispatched.append(
        (op, payload)
    )

    async def run():
        reader = asyncio.StreamReader()
        reader.feed_data(_luci_frame(0x32, b"19", good_crc=False))
        reader.feed_data(_luci_frame(0x32, b"25"))
        reader.feed_eof()
        client._open = AsyncMock(return_value=(reader, Mock(drain=AsyncMock())))
        task = asyncio.ensure_future(client._event_loop())
        for _ in range(50):
            await asyncio.sleep(0.01)
            if dispatched:
                break
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task

    asyncio.run(run())
    assert dispatched == [(0x32, b"25")]


def test_next_and_previous_track_inject_swipe_keys(api):
    client = _client(api)
    client.async_send_cmd = AsyncMock()

    async def run():
        await client.next_track()
        await client.previous_track()

    asyncio.run(run())
    assert client.async_send_cmd.await_args_list == [
        call("keyvalue 31"),
        call("keyvalue 30"),
    ]


def test_speaker_partner_is_found_by_type_next_to_a_b100(api):
    sub = {"type": "B100", "ID": "TESTSUB01"}
    speaker = {"type": "A100", "ID": "STEST0001", "name": "Kitchen"}
    st = api.RevoxState(paired=[sub, speaker])
    assert st.paired_speaker is speaker
    assert st.unpair_speaker_target is speaker
    assert st.kleernet_partner is None  # two partners: still ambiguous overall
    assert api.RevoxState(paired=[sub]).paired_speaker is None
    assert api.RevoxState(paired=[sub]).unpair_speaker_target is None
    two = api.RevoxState(paired=[speaker, {**speaker, "ID": "STEST0002"}, sub])
    assert two.paired_speaker is speaker
    assert two.unpair_speaker_target is None


# -- connection failures and malformed replies -------------------------------


class _FakeSpeaker:
    """Answers control-port gets from a table; ``None`` closes the connection."""

    def __init__(self, api, replies):
        self.api = api
        self.replies = replies
        self.reader = asyncio.StreamReader()

    def write(self, data):
        group, cmd = int.from_bytes(data[2:4], "big"), data[4]
        reply = self.replies.get((group, cmd), b"")
        if reply is None:
            self.reader.feed_eof()
        elif isinstance(reply, Exception):
            self.reader.set_exception(reply)
        else:
            self.reader.feed_data(self.api._build_frame(group, cmd + 1, reply))

    async def drain(self):
        pass


def _speaker_client(api, **over):
    replies = {
        (2, 0x37): json.dumps(DEV).encode(),
        (2, 0x3C): json.dumps(PLAY).encode(),
        (3, 0x03): json.dumps(MULTI).encode(),
        (3, 0x56): json.dumps(KLEER).encode(),
        (2, 0x8D): json.dumps(TIMER).encode(),
    }
    keys = {"dev": (2, 0x37), "play": (2, 0x3C), "multi": (3, 0x03)}
    replies.update({keys[k]: v for k, v in over.items()})
    speaker = _FakeSpeaker(api, replies)
    client = _client(api)
    client._open = AsyncMock(return_value=(speaker.reader, speaker))
    client._close = AsyncMock()
    return client


def test_full_poll_against_fake_speaker(api):
    async def run():
        return await _speaker_client(api).async_get_state()

    assert asyncio.run(run()).serial == DEV["SN"]


@pytest.mark.parametrize("failure", [None, ConnectionResetError("reset")])
@pytest.mark.parametrize("which", ["dev", "play"])
def test_connection_lost_during_poll_is_a_revox_error(api, which, failure):
    async def run():
        client = _speaker_client(api, **{which: failure})
        with pytest.raises(api.RevoxError):
            await client.async_get_state()
        client._close.assert_awaited_once()

    asyncio.run(run())


@pytest.mark.parametrize("reply", [b"", b'{"Name":"trunc', b"[]"])
def test_unreadable_device_status_fails_the_poll(api, reply):
    """An empty first poll would key every entity on the host, not the serial."""

    async def run():
        with pytest.raises(api.RevoxError):
            await _speaker_client(api, dev=reply).async_get_state()

    asyncio.run(run())


def test_non_object_optional_reply_is_ignored(api):
    async def run():
        return await _speaker_client(api, multi=b"[]").async_get_state()

    state = asyncio.run(run())
    assert state.paired == [] and state.serial == DEV["SN"]


def test_reset_while_awaiting_ack_is_not_an_error(api):
    async def run():
        reader = asyncio.StreamReader()
        reader.set_exception(ConnectionResetError("reset"))
        client = _client(api)
        client._open = AsyncMock(return_value=(reader, Mock(drain=AsyncMock())))
        client._close = AsyncMock()
        await client.restart()
        client._close.assert_awaited_once()

    asyncio.run(run())


def test_failed_command_write_is_a_revox_error(api):
    async def run():
        client = _client(api)
        writer = Mock(drain=AsyncMock(side_effect=ConnectionResetError("reset")))
        client._open = AsyncMock(return_value=(asyncio.StreamReader(), writer))
        client._close = AsyncMock()
        with pytest.raises(api.RevoxError):
            await client.play()
        client._close.assert_awaited_once()

    asyncio.run(run())


def test_event_loop_survives_an_undecodable_push(api):
    client = _client(api)
    received = []
    client._event_callback = received.append
    client._close = AsyncMock()

    async def run():
        reader = asyncio.StreamReader()
        reader.feed_data(_luci_frame(0x2A, b"[]"))
        reader.feed_data(_luci_frame(0x2A, b'{"Window CONTENTS":{"PlayState":[]}}'))
        reader.feed_data(_luci_frame(0x40, b"33"))
        client._open = AsyncMock(return_value=(reader, Mock(drain=AsyncMock())))
        task = asyncio.ensure_future(client._event_loop())
        for _ in range(50):
            await asyncio.sleep(0.01)
            if task.done() or any("volume" in p for p in received):
                break
        alive = not task.done()
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        return alive

    assert asyncio.run(run())
    assert received[-1] == {"volume": 33, "_activity": True}


def test_speaker_inactive_does_not_select_the_old_source(api):
    """SPEAKER_INACTIVE,4 names the source being left (docs/HARDWARE.md)."""
    client = _client(api)
    assert client._parse_event(0x46, b"SPEAKER_INACTIVE,4") == {"_activity": True}
