"""Check V44 storage boundaries, including optional private image references."""

import importlib
import json
import struct
from pathlib import Path

import pytest


@pytest.fixture
def layout(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1] / "tools"))
    return importlib.import_module("a100_settings")


def test_sparse_defaults(layout):
    page = bytearray(2048)
    page[0] = 0x5A
    page[16:33] = b"\x14\1\1\1A100 Speaker\0"
    page[48:50] = bytes([100, 19])
    page[0x424] = 1
    page[0x432:0x435] = bytes([0xAA, 100, 10])
    for offset in (0x24, 0x439, 0x459):
        page[offset : offset + 9] = b"REDACT_ME"
    struct.pack_into("<I", page, 0x42C, 0x1234)
    result = layout.settings(page, "atmel")
    assert result["differs_from_defaults"] == []
    assert result["error_counts"]["source"] == 0x1234
    assert "REDACT_ME" not in json.dumps(result)
    page[0x430] = 0xC8
    page[0x41F] = page[0x458] = 1
    page[0xC] = 255
    result = layout.settings(page[:0x4DC], "stm32")
    assert result["stm32_reset_gate"] and result["primary_valid"]
    assert result["power_source_valid"] and result["power_source"] == 8
    assert result["auto_on"] and result["shutdown"]
    assert not result["last_source_terminated"]
    assert set(result["differs_from_defaults"]) == {
        "power",
        "last_source_data",
        "passphrase",
    }


@pytest.mark.parametrize(("offset", "value"), [(0, 0), (16, 101), (49, 43), (50, 5)])
def test_primary_limits(layout, offset, value):
    data = bytearray(2048)
    data[0], data[16], data[49], data[50] = 0x5A, 100, 42, 4
    data[0x430] = 0x89
    result = layout.settings(data, "atmel")
    assert result["primary_valid"]
    assert not result["max_volume_valid"] and not result["power_source_valid"]
    data[offset] = value
    assert not layout.settings(data, "atmel")["primary_valid"]


@pytest.mark.parametrize(
    ("model", "starts"),
    [("atmel", [0, 409, 818, 1227, 1636]), ("stm32", [0, 409, 819, 1228, 1638])],
)
def test_preset_boundaries(layout, model, starts):
    page = bytearray(2048)
    for i, payload in zip(
        starts, [b"", b"x" * 409, b"\xff", b"[]", b'{"url":"REDACT_ME"}'], strict=True
    ):
        page[i : i + len(payload)] = payload
    rows = layout.presets(page, model)
    assert [r["offset"] for r in rows] == starts
    assert [r["state"] for r in rows] == [
        "empty",
        "unterminated",
        "invalid JSON",
        "other JSON",
        "object",
    ]
    assert "REDACT_ME" not in json.dumps(rows)
    page[-1] = 255
    assert all(r["state"] == "uninitialized" for r in layout.presets(page, model))


def test_journal_markers(layout):
    data = bytearray([255] * 4096)
    assert layout.journal(data)["last_checksum_ok"] is None
    data[0] = data[8] = data[24] = 0
    data[5] = 0xAA
    assert layout.journal(data) == {
        "leading_records": 2,
        "later_zero_marker": True,
        "unexpected_trailers": 1,
        "checksum_errors": 2,
        "last_checksum_ok": False,
    }


def test_journal_checksums_do_not_change_marker_selection(layout):
    data = bytearray([255] * 4096)
    record = bytes.fromhex("00 ab 1e 61 04 aa d9 01")
    data[:16] = record * 2
    assert layout.journal(data)["checksum_errors"] == 0
    data[2] ^= 1
    assert layout.journal(data)["last_checksum_ok"]
    data[15] ^= 1
    result = layout.journal(data)
    assert result["leading_records"] == 2
    assert result["checksum_errors"] == 2
    assert not result["last_checksum_ok"]


def test_wrong_block(layout):
    with pytest.raises(ValueError):
        layout.settings(bytes(0x4DC), "atmel")
    with pytest.raises(ValueError):
        layout.presets(bytes(2047), "stm32")
    with pytest.raises(ValueError):
        layout.journal(bytes(2048))


def test_local_storage_paths(layout):
    boot = importlib.import_module("a100_boot")
    paths = [boot.HOST / f"A100_{name}_host.bin" for name in ("ATMEL", "ST32")]
    if not all(path.is_file() for path in paths):
        pytest.skip("Optional private A100 controller images absent")
    atmel, stm32 = (path.read_bytes() for path in paths)
    boot.compare(atmel, stm32)  # Check both V44 hashes.
    for image, base, start, save, name in (
        (atmel, boot.BASE, 0x35A14, 0x3CC04, 0x30468),
        (stm32, boot.ST_BASE, 0x08012878, 0x08012AC4, 0x080128FC),
    ):
        assert image.startswith(layout.DEFAULT_SPANS[0x14][1], name - base)
        assert list(boot.calls(image, base, save, start, start + 0x90))
    # The controller updates contain the same radio code and NVM pointers.
    radio = atmel[0x26C : 0x26C + 100272]
    assert stm32.startswith(radio, 0x1ADF3)
    for delta, ptr, read, write, address in (
        (0x1100, 0x9130, 0x42BA, 0x43C2, 0x1D000),
        (0xE100, 0xA386, 0x47E7, 0x48F2, 0x1E000),
    ):
        assert struct.unpack_from("<I", radio, delta + ptr)[0] == address
        assert struct.unpack_from("<I", radio, delta + ptr - 12)[0] == 0x1F000
        for pc in (read, write):
            assert radio.startswith(
                b"\x79\x05\x90" + ptr.to_bytes(2, "big"), delta + pc - 2
            )
