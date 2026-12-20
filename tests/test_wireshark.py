"""Exercise the Lua decoder with synthetic traffic when Wireshark is available."""

import shutil
import subprocess
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[1] / "tools" / "studioart.lua"


def _tool(name):
    binary = shutil.which(name) or f"/Applications/Wireshark.app/Contents/MacOS/{name}"
    if not Path(binary).is_file():
        pytest.skip(f"{name} is not installed")
    return binary


def decode(tmp_path, ports, *packets):
    capture = tmp_path / "synthetic.pcapng"
    subprocess.run(
        [_tool("text2pcap"), "-q", "-T", ports, "-", str(capture)],
        input="".join(f"0000 {p.hex(' ')}\n\n" for p in packets),
        text=True,
        check=True,
    )
    fields = ("group", "cmd", "value", "op", "status", "verb", "timer", "remaining")
    result = subprocess.run(
        [
            _tool("tshark"),
            "-n",
            "-X",
            f"lua_script:{SCRIPT}",
            "-r",
            str(capture),
            "-Y",
            "studioart || _ws.lua.error",
            "-T",
            "fields",
            *(arg for field in fields for arg in ("-e", f"studioart.{field}")),
            "-e",
            "_ws.col.Info",
            "-e",
            "_ws.expert.message",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    assert "Lua Error" not in result.stdout + result.stderr
    return result.stdout


def test_control_reassembly_and_privacy(api, tmp_path):
    volume = api._build_frame(2, 0x2A, b"\x25")
    unpair = api._build_frame(3, 5, b"PRIVATE")
    output = decode(
        tmp_path,
        "59422,50007",
        volume[:1],
        volume[1:] + unpair,
        b"cmd url http://PRIVATE\r\n",
    )
    assert "2,3\t0x2a,0x05\t37" in output
    assert "url" in output
    assert "PRIVATE" not in output


def test_bass_boost_command_mirror_and_readback(api, tmp_path):
    command = b"cmd bassboost 1\r\n"
    output = decode(tmp_path, "59422,50007", command + b"cmd basssboost 0 \r\n")
    assert "cmd bassboost=1 | cmd basssboost=0" in output
    header = bytes.fromhex("00000200 7000 1234 0011")
    assert "Mirror cmd bassboost=1" in decode(tmp_path, "7777,59422", header + command)
    reply = api._build_frame(3, 0x11, b'{"value":0,"ID":"PRIVATE"}')
    ack = api._build_frame(0xFF, 0xFF, b'{"cmd":"BASS_BOOST:0 OK\\r\\n"}')
    output = decode(tmp_path, "50007,59422", reply, ack)
    assert "3\t0x11\t0" in output
    assert "Bass Boost=0 OK" in output
    assert "PRIVATE" not in output


def test_b100_settings_hide_serial(api, tmp_path):
    writes = b"".join(
        api._build_frame(3, cmd, b'{"ID":"PRIVATE","value":%d}' % value)
        for cmd, value in ((8, 4), (11, 42), (14, 25), (18, 1))
    )
    output = decode(tmp_path, "59422,50007", writes)
    assert "B100 gain=4 (-2 dB)" in output
    assert "Set B100 crossover=42 (79 Hz)" in output
    assert "B100 phase=25 (45 deg)" in output
    assert "B100 Bass Boost=1" in output
    assert "PRIVATE" not in output
    reply = api._build_frame(3, 10, b'{"value":70,"ID":"PRIVATE"}')
    assert "B100 crossover=70 (123 Hz)" in decode(tmp_path, "50007,59422", reply)


def test_s100_partner_settings(api, tmp_path):
    settings = (
        (0x2F, "A100 gain", 6),
        (0x32, "A100 distance", 17),
        (0x35, "external sub distance", 20),
        (0x38, "B100 distance", 42),
        (0x3B, "B100 gain", 254),
        (0x3E, "B100 enable", 1),
    )
    requests, replies = [], []
    for cmd, _, value in settings:
        requests.append(api._build_frame(3, cmd - 1, b""))
        requests.append(api._build_frame(3, cmd + 1, bytes([value])))
        replies.append(api._build_frame(3, cmd, bytes([value])))
    sent = decode(tmp_path, "59422,50007", *requests)
    received = decode(tmp_path, "50007,59422", *replies)
    for cmd, name, value in settings:
        assert f"G3 0x{cmd - 1:02X} Get S100 {name}" in sent
        assert f"G3 0x{cmd + 1:02X} Set S100 {name}={value}" in sent
        assert f"G3 0x{cmd:02X} S100 {name}={value}" in received
    assert "B100 distance=42 (4.2 m)" in received
    assert "B100 gain=254 (signed -2)" in received


def test_standby_timer_readback(api, tmp_path):
    reply = api._build_frame(2, 0x8E, b'{"timersty":1,"delay":60,"remain":59}')
    assert "\t60\t59\t" in decode(tmp_path, "50007,59422", reply)
    request = bytes.fromhex("000500028f003c")
    assert "\t60\t" in decode(tmp_path, "59422,50007", request)
    cancel = bytes.fromhex("000500028fffff")
    output = decode(tmp_path, "59422,50007", cancel)
    assert "Cancel standby timer" in output
    assert "65535" not in output
    assert "\t0\t" in output


def test_key_requests_and_max_volume(api, tmp_path):
    output = decode(tmp_path, "59422,50007", b"cmd keyvalue 31\r\ncmd keyvalue 30\r\n")
    assert "keyvalue 31 (next)" in output and "keyvalue 30 (previous)" in output
    reply = api._build_frame(255, 255, b'{"cmd":"Volume max get:100 OK\\r\\n"}')
    assert "Max volume limit=100" in decode(tmp_path, "50007,59422", reply)


def test_track_key_direction(api, tmp_path):
    frames = bytes.fromhex("00 03 00 02 3e 00 03 00 02 3f")
    incoming = decode(tmp_path, "50007,59422", frames)
    assert "Previous key push" in incoming and "Next key push" in incoming
    outgoing = decode(tmp_path, "59422,50007", frames)
    assert "Previous track/preset request" in outgoing and "key push" not in outgoing
    mirror = bytes.fromhex("00000200 7000 1234 0005") + frames[:5]
    assert "Mirror G2 0x3E Previous track/preset request" in decode(
        tmp_path, "7777,59422", mirror
    )
    unexpected = api._build_frame(2, 0x3E, b"x")
    assert "key push" not in decode(tmp_path, "50007,59422", unexpected)


def test_controller_diagnostics(api, tmp_path):
    flags = api._build_frame(2, 0x45, b"\x00") + api._build_frame(2, 0x48, b"\x01")
    output = decode(tmp_path, "50007,59422", flags)
    assert "Automatic updates=0" in output and "Multi-room mode=1" in output
    rssi = bytes.fromhex("0000010097019d890003") + b"-67"
    assert "Wi-Fi RSSI=-67 dBm" in decode(tmp_path, "7777,59422", rssi)


def test_luci_directions_and_mirror(api, tmp_path):
    request = api._build_event_frame(0x6A, b"SETLEFT")
    assert "SETLEFT" in decode(tmp_path, "59422,7777", request)
    control = api._build_frame(2, 0x03, b"\x19")
    header = bytes.fromhex("00000200 7000 1234 0006")
    output = decode(tmp_path, "7777,59422", header, control)
    assert "2\t0x03\t25\t0x0070\t0" in output
    cast = bytes.fromhex("00000201ee0130910000")
    assert "0x01ee\t1" in decode(tmp_path, "7777,59422", cast)
