"""Summarize private A100 V44 flash blocks offline without printing stored text."""

import argparse
import json
import struct
from pathlib import Path

PAGE = 2048
SLOT = PAGE // 5

# Raw flash offsets, including the 16-byte header on both builds.
# Only the explicitly assigned bytes participate in the defaults comparison.
DEFAULTS = {
    0x000: ("magic", 0x5A),
    0x010: ("volume", 20),
    0x011: ("standby_flag", 1),
    0x012: ("reset_flag", 1),
    0x013: ("loudness", 1),
    0x030: ("unknown_030", 100),
    0x031: ("source", 19),
    0x032: ("preset_index", 0),
    0x033: ("disable_aux_auto_switch", 0),
    0x424: ("aux_high_sensitivity", 1),
    0x425: ("bass_boost", 0),
    0x426: ("multiroom_mode", 0),
    0x427: ("ota_auto_flag", 0),
    0x430: ("power", 0),
    0x431: ("p100_lr_invert", 0),
    0x432: ("max_volume_marker", 0xAA),
    0x433: ("max_volume", 100),
    0x434: ("d83_frequency_code", 10),
    0x435: ("connect_wifi_flag", 0),
}
DEFAULT_SPANS = {
    0x014: ("name", b"A100 Speaker\0"),
    0x034: ("use_test_url", bytes(4)),
    0x038: ("last_source_data", bytes(1000)),
    0x438: ("ssid", b"\0"),
    0x458: ("passphrase", b"\0"),
}


def settings(data: bytes, model: str) -> dict:
    """Report raw values and validation decisions before any RAM fixups."""
    if model not in ("atmel", "stm32"):
        raise ValueError("Unknown controller")
    if len(data) != PAGE and not (model == "stm32" and len(data) == 0x4DC):
        raise ValueError("Expected a 2048-byte page or 1244-byte STM32 record")
    values = {name: data[i] for i, (name, _) in DEFAULTS.items()}
    changed = [name for i, (name, value) in DEFAULTS.items() if data[i] != value]
    changed.extend(
        name
        for i, (name, span) in DEFAULT_SPANS.items()
        if not data.startswith(span, i)
    )
    power = values["power"]
    return {
        "raw": values,
        "differs_from_defaults": changed,
        "stm32_reset_gate": model == "stm32" and data[0xC] == 0xFF,
        "primary_valid": (
            data[0] == 0x5A
            and data[0x10] <= 100
            and data[0x32] <= 4
            and data[0x31] <= 42
        ),
        "power_source": power & 63,
        "auto_on": bool(power & 64),
        "shutdown": bool(power & 128),
        "power_source_valid": (power & 63) <= 8,
        "max_volume_valid": data[0x432] == 0xAA and data[0x433] <= 100,
        "last_source_terminated": data[0x41F] == 0,
        "error_counts": {
            name: struct.unpack_from("<I", data, offset)[0]
            for name, offset in (("libre", 0x420), ("d83", 0x428), ("source", 0x42C))
        },
    }


def presets(data: bytes, model: str) -> list[dict]:
    """Inspect the five slots without emitting any JSON keys or payload data."""
    if model not in ("atmel", "stm32"):
        raise ValueError("Unknown controller")
    if len(data) != PAGE:
        raise ValueError("Expected a 2048-byte preset page")
    rows = []
    for i in range(5):
        start = i * SLOT if model == "atmel" else i * PAGE // 5
        raw = data[start : start + SLOT]
        payload, nul, _ = raw.partition(b"\0")
        if data[-1] == 0xFF:
            state = "uninitialized"
        elif not payload:
            state = "empty"
        elif not nul:
            state = "unterminated"
        else:
            try:
                obj = json.loads(payload.decode("utf-8"))
            except ValueError:
                state = "invalid JSON"
            else:
                state = "object" if isinstance(obj, dict) else "other JSON"
        rows.append({"slot": i + 1, "offset": start, "state": state})
    return rows


def journal(data: bytes) -> dict:
    """Check the occupied prefix and its additive checksums without exposing IDs."""
    if len(data) != 4096:
        raise ValueError("Expected a 4096-byte D83 journal")
    markers = data[::8]
    count = next((i for i, m in enumerate(markers) if m), len(markers))
    # MU 0x7A76 / CU 0x8D00 start at one and sum six bytes including 00 and AA.
    checks = [
        stored == 1 + sum(body)
        for body, stored in struct.iter_unpack("<6sH", data[: count * 8])
    ]
    return {
        "leading_records": count,
        "later_zero_marker": 0 in markers[count:],
        "unexpected_trailers": sum(x != 0xAA for x in data[5 : count * 8 : 8]),
        "checksum_errors": checks.count(False),
        "last_checksum_ok": checks[-1] if checks else None,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("block", choices=("settings", "presets", "journal"))
    parser.add_argument("file", type=Path)
    parser.add_argument("--model", choices=("atmel", "stm32"))
    args = parser.parse_args()
    if args.block != "journal" and not args.model:
        parser.error("--model is required for controller blocks")
    try:
        blob = args.file.read_bytes()
        if args.block == "journal":
            result = journal(blob)
        else:
            reader = settings if args.block == "settings" else presets
            result = reader(blob, args.model)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))
