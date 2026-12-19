"""Sanitized A100 service log samples."""

import runpy
from pathlib import Path

import pytest

pytest.importorskip("termios")
describe = runpy.run_path(str(Path(__file__).parents[1] / "tools/standby_serial.py"))[
    "describe"
]


def test_serial_log_filter():
    assert describe(b"ID:028d") == "G2 0x8D"
    assert describe(b'{"timersty":0} 14') == "Standby timer off"
    active = b'{"timersty":1,"delay":60,"remain":57} 37'
    assert describe(active) == "Standby 60 min, 57 left"
    for private in (b"ID:028d private", b'{"SSID":"private"}', active + b" private"):
        assert describe(private) is None
