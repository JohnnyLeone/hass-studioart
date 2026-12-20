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
