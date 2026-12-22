"""Synthetic 8051 bytes. No firmware required."""

import runpy
import struct
from pathlib import Path

import pytest

d83 = runpy.run_path(str(Path(__file__).parents[1] / "tools/d83_image.py"))


def test_split_address_loads_are_found():
    # MOV R2,#0x60 ; MOV R3,#0x90 ; LCALL 0x2BC9, then a string at 0x9060.
    code = bytearray(0x7100)
    code[0x10:0x17] = bytes([0x7A, 0x60, 0x7B, 0x90, 0x12, 0x2B, 0xC9])
    code[0x7060:0x706C] = b"Pair Start\r\x00"
    assert dict(d83["strings"](bytes(code)))[0x9060] == "Pair Start"
    assert d83["loads"](bytes(code), 0x9060) == [0x2010]
    # The high byte alone, or loads too far apart, are not a reference.
    code[0x12:0x14] = b"\x00\x00"
    code[0x40:0x42] = bytes([0x7B, 0x90])
    assert d83["loads"](bytes(code), 0x9060) == []


def test_split_rejects_other_images():
    with pytest.raises(ValueError, match="A100 V44"):
        d83["split"](bytes(243028))


def test_image_bounds_use_bank_and_inclusive_end():
    update = bytearray(0x10200)
    struct.pack_into("<H2x3H", update, 0x10001, 64, 0x100, 0x2000, 0x2010)
    update[0x10120:0x1012C] = struct.pack("<HHH", 0x2040, 0x207F, 0) * 2
    bounds = d83["image_bounds"]
    assert bounds(update, 0x10000) == (0x10100, 0x10180)
    with pytest.raises(ValueError, match="range"):
        bounds(update[:0x1017F], 0x10000)
    update[0x10127] ^= 1
    with pytest.raises(ValueError, match="descriptors"):
        bounds(update, 0x10000)


def test_local_d83_layout_and_switches():
    image = Path(__file__).parents[1] / "fw/host-images/A100_ATMEL_host.bin"
    if not image.is_file():
        pytest.skip("Optional private A100 controller image absent")
    parts = d83["split"](image.read_bytes())
    assert {k: len(v) for k, v in parts.items()} == {
        "boot": 2904,
        "MU": 29789,
        "CU": 34476,
    }
    assert struct.unpack_from("<I", parts["boot"], 0xB54) == (0x1F000,)
    for role, start, pair, finish in (
        ("MU", 0x3C61, 0x3CB8, 0x3EE7),
        ("CU", 0x4080, 0x40D0, 0x448C),
    ):
        ((pc, cases),) = d83["command_switches"](parts[role])
        assert pc == start and cases[1] == pair
        assert cases[0x15 if role == "MU" else 0x14] == finish


def test_command_switch_decodes_chained_tests():
    # MOVX A,@DPTR ; ANL A,#0x3F, then: DEC A ; JZ +4 (case 1)
    # DEC A ; JNZ +3 ; LJMP 0x4000 (case 2), ADD A,#0xFE ; JZ +0 (case 4),
    # DEC A ; JZ +0 (case 5), DEC A ; JNZ +3 ; LJMP 0x5000 (case 6), end.
    body = bytes.fromhex("e0543f1460 041470 03 02400024fe 60 0014 60 00")
    body += bytes.fromhex("14 70 03 02500002 6000")
    code = bytearray(0x100)
    code[0x10 : 0x10 + len(body)] = body
    ((address, cases),) = d83["command_switches"](bytes(code))
    assert address == 0x2010
    assert cases == {1: 0x201A, 2: 0x4000, 4: 0x2020, 5: 0x2023, 6: 0x5000}
