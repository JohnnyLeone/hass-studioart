"""Synthetic ADAU1761-family words. No firmware required."""

import runpy
from pathlib import Path

import pytest

dsp = runpy.run_path(str(Path(__file__).parents[1] / "tools/a100_dsp.py"))


def _section(src, dst, p):
    word = dsp["_B100"]["Word"]
    return [
        word(dst + 2, p + 3, 0x2000),
        word(dst + 1, p + 4, 0x2200),
        word(dst - 1, p + 3, 0x3400),
        word(dst - 2, p + 4, 0x2200),
        word(src, p, 0x2200),
        word(src - 1, p + 1, 0x2200),
        word(src - 2, p + 2, 0x2200),
        word(dst, 0, 0xE200),
        word(dst + 3, 0, 0xF200),
    ]


def test_single_precision_sections_chain_by_data_index():
    words = _section(0x80C, 0x812, 69) + _section(0x812, 0x81E, 74)
    assert list(dsp["biquads"](words, 80)) == [
        (0, 69, 0x80C, 0x812),
        (9, 74, 0x812, 0x81E),
    ]
    # A parameter block past the end of parameter RAM is not a section.
    assert not list(dsp["biquads"](_section(1, 4, 78), 80))
    words = _section(0x80C, 0x812, 69)
    words[5] = words[5]._replace(operand=71)
    assert not list(dsp["biquads"](words, 80))


def test_rejects_other_images():
    with pytest.raises(ValueError, match="A100 V44"):
        dsp["report"](bytes(243028))


def test_tables_are_located_from_detector_code():
    word = dsp["_B100"]["Word"]
    # A 45-entry table at P10, hold at P55 and decay at P56, as in DSP20E.
    words = [
        word(0x1FFD, 56, 0x2267),
        word(0, 11, 0xA100),
        word(0, 10, 0xA100),
    ]
    params = [0.0] * 60
    params[10:55] = [10 ** (0.5 - 0.15 * max(0, i - 24)) for i in range(45)]
    raw = [0] * 60
    raw[55] = 1392
    params[56] = 26 / 2**23
    ((pc, start, gains, hold, decay),) = dsp["tables"](words, raw, params)
    assert (pc, start, len(gains), hold) == (0, 10, 45, 1392)
    assert round(decay, 1) == 14.3
    gain = dsp["table_gain_db"]
    assert round(gain(gains, -60), 6) == 10
    assert round(gain(gains, 0), 6) == -8  # six 3 dB steps past entry 24
    assert gain(gains, 99) == gain(gains, 42)  # clamps to the last entry
