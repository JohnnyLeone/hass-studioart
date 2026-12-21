"""V44 startup data and scheduler checks without contacting a speaker."""

import importlib
from pathlib import Path

import pytest


@pytest.fixture
def timers(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1] / "tools"))
    return importlib.import_module("a100_timers")


def test_initializer_runs_and_overlapping_copy(timers):
    # Two literals, then copy five bytes from two bytes back.
    assert timers.expand(b"\x3bAB\x02", 7) == b"ABABABA"
    # Extended literal and zero counts, then a short literal and two zeros.
    assert timers.expand(b"\x00\x03\x01XY\x22Z", 6) == b"XY\0Z\0\0"
    assert timers.expand(b"\x01\x03", 3) == bytes(3)


@pytest.mark.parametrize(
    "data", [b"\x00", b"\x12", b"\x19\x00", b"\x19\x01", b"\x41", b"\x10\x00"]
)
def test_invalid_initializer(timers, data):
    with pytest.raises(ValueError):
        timers.expand(data, 3)


def test_reject_unrecognized_controller(timers):
    with pytest.raises(ValueError, match="Atmel V44"):
        timers.compare(b"", b"")


def test_local_v44_timer_tables(timers):
    atmel = timers.HOST / "A100_ATMEL_host.bin"
    stm32 = timers.HOST / "A100_ST32_host.bin"
    if not (atmel.is_file() and stm32.is_file()):
        pytest.skip("Optional private A100 controller images absent")
    rows = timers.compare(atmel.read_bytes(), stm32.read_bytes())
    assert [row[0] for row in rows] == [*range(1, 16), *range(17, 21)]
    assert (6, 5, 1000, 0x2F312, 0x08006658) in rows
    assert (9, 0, 3000, 0x2F446, 0x08006766) in rows
    assert (11, 0, 2000, 0x2F47A, 0x08006784) in rows
