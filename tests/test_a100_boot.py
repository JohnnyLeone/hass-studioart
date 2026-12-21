"""Synthetic Thumb examples and optional checks against both private V44 images."""

import importlib
import struct
from collections import Counter
from pathlib import Path

import pytest


@pytest.fixture
def boot(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1] / "tools"))
    return importlib.import_module("a100_boot")


@pytest.mark.parametrize(
    ("prefix", "value"),
    [
        ((), None),
        ((0x2103,), None),  # MOVS R1, #3
        ((0x2003,), 3),
        ((0x20C8, 0x0040), 400),  # 200 << 1
        ((0x20FF, 0x3091), 400),  # 255 + 145
        ((0x2001, 0x7020), 1),  # STRB R0, [R4]
        ((0x2001, 0x0041), None),  # shift into R1
    ],
)
def test_call_arguments(boot, prefix, value):
    code = struct.pack(f"<{len(prefix) + 2}H", *prefix, 0xF000, 0xF801)
    end = 0x1000 + len(code)
    assert list(boot.calls(code, 0x1000, end + 2, 0x1000, end)) == [(end - 4, value)]
    assert not list(boot.calls(code, 0x1000, end, 0x1000, end))


def test_backward_call(boot):
    code = struct.pack("<3H", 0x2004, 0xF7FF, 0xFFFD)
    assert list(boot.calls(code, 0, 0, 0, len(code))) == [(2, 4)]


def test_switch_follows_short_branches(boot):
    # Three entries and a default. Entry 1 jumps ahead, entry 2 jumps back.
    code = bytes([3, 3, 4, 5, 0, 0]) + struct.pack("<4H", 0, 0xE000, 0xE7FC, 0)
    assert list(boot.switch_targets(code, 0x100, 0x100)) == [0x106, 0x10C, 0x106]


def test_unknown_firmware(boot):
    with pytest.raises(ValueError, match="Atmel V44"):
        boot.trace(b"", b"")


def test_local_boot_paths(boot):
    images = [boot.HOST / f"A100_{name}_host.bin" for name in ("ATMEL", "ST32")]
    if not all(path.is_file() for path in images):
        pytest.skip("Optional private A100 controller images absent")
    builds = boot.trace(*(path.read_bytes() for path in images))
    assert builds["Atmel"]["vectors"] == (0x20007FF0, 0x3B0ED)
    assert builds["STM32"]["vectors"] == (0x20006180, 0x080050CD)
    assert builds["Atmel"]["init"] == (
        0x34A34,
        0x3256C,
        0x3DB9C,
        0x331FA,
        0x3C974,
        0x3A0B0,
        0x3A10C,
        0x37E30,
        0x3A8DC,
    )
    assert builds["STM32"]["init"] == (
        0x0800BDD0,
        0x08011AEC,
        0x08010784,
        0x0801075C,
        0x080109E4,
        0x08010A1C,
        0x080106DC,
        0x08010928,
        0x08010954,
    )
    assert builds["Atmel"]["cases"] == (
        0x2EE8A,
        0x2EF0C,
        0x2EF9A,
        0x2EFA4,
        0x2F02A,
        0x2F056,
    )
    assert builds["STM32"]["cases"] == (
        0x0800CBD4,
        0x0800CCAA,
        0x0800CD5E,
        0x0800CD66,
        0x0800CDDC,
        0x0800CE10,
    )
    for result in builds.values():
        assert Counter(arg for _, arg in result["callers"]) == {
            0: 3,
            1: 2,
            3: 1,
            4: 2,
            5: 1,
        }
        assert result["close_ms"] == result["standby_ms"] == (100, 100)
        assert result["open_ms"] == (100, 100, 100, 100, 100, 400)
        assert result["jobs"] == (0x20, 0x57, 0x62, 0x3F, 0x54)
        assert result["timers"] == (2, 7, 1, 3, 4)
