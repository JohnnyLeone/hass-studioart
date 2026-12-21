"""Synthetic 8051 bytes. No firmware required."""

import runpy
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
