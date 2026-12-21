"""Synthetic SigmaDSP words and filter coefficients. No firmware required."""

import math
import runpy
import struct
from pathlib import Path

import pytest

dsp = runpy.run_path(str(Path(__file__).parents[1] / "tools/b100_dsp.py"))


def test_word_and_parameter_formats():
    assert dsp["decode"](bytes.fromhex("0092562201")) == [(18, 0x256, 0x2201)]
    assert dsp["fixed"](0x00800000) == 1
    assert dsp["fixed"](0x0F800000) == dsp["fixed"](0xFF800000) == -1
    with pytest.raises(ValueError, match="B100 V15"):
        dsp["report"](bytes(46120), False)


def test_service_table_matches_help_and_stops_at_null_handler():
    image = bytearray(0x3400)
    base = 0x08004000
    image[12:19] = b"?\0HELP\0"
    for offset in (0x1540, 0x33B8):
        struct.pack_into("<I", image, offset, base + 64)
    for offset, name in ((64, 12), (76, 14), (100, 14)):
        struct.pack_into("<III", image, offset, base + name, 0, base + 33)
    assert dsp["service_table"](image) == [("?", base + 32), ("HELP", base + 32)]
    image[0x33B8] = 0
    with pytest.raises(ValueError, match="tables differ"):
        dsp["service_table"](image)


def test_local_service_report(capsys):
    image = Path(__file__).parents[1] / "fw/b100/B100_V15_firmware.bin"
    if not image.is_file():
        pytest.skip("Optional private V15 image absent")
    dsp["report"](image.read_bytes(), False, service=True)
    rows = capsys.readouterr().out.splitlines()
    assert len(rows) == 23
    assert rows[1:3] == ["0x08007318  ?", "0x08007318  HELP"]
    assert "0x0800C41C  SETDSP" in rows
    assert "0x0800C3A8  MCUVER" in rows
    assert rows[-1] == "0x0800C3D8  reboot"


def test_biquad_requires_matching_feedback_and_input_history():
    word = dsp["Word"]
    block = [
        word(22, 0x203, 0x2001),
        word(21, 0x204, 0x2201),
        word(19, 0x203, 0x3401),
        word(18, 0x204, 0x2201),
        word(10, 0x200, 0x2201),
        word(9, 0x201, 0x2201),
        word(8, 0x202, 0x2201),
        word(0, 0, 1),
        word(20, 0, 0xE201),
        word(23, 0, 0xF201),
    ]
    assert list(dsp["biquads"](block)) == [(0, 0, 10, 20)]
    block[6] = word(7, 0x202, 0x2201)
    assert not list(dsp["biquads"](block))


def test_butterworth_at_quarter_sample_rate():
    b = 1 / (2 + math.sqrt(2))
    result = dsp["section"]([b, 2 * b, b, 0, 1 - 4 * b])
    assert result == pytest.approx((12000, 1 / math.sqrt(2), -3.0103))


def test_loudness_split():
    split = dsp["loudness"]
    assert split(50, False) == (-50, -math.inf)
    assert split(29, True) == (-71, 0)
    assert split(30, True) == (-20, -50)
    assert split(50, True) == (-20, -30)
    assert split(80, True) == (-20, 0)
    assert split(85, True) == (-15, 0)


def test_peak_operands_and_timing():
    word = dsp["Word"]
    words = [word(0, 0, 1)] * 44
    words[15] = word(0x1FFE, 0x222, 0x2267)
    words[20] = word(0x1FFE, 0x221, 0x2001)
    words[32] = word(0, 0x201, 0xA101)
    words[34] = word(0, 0x200, 0xA101)
    raw = (1 << 23,) * 33 + (2400, 273)
    block = dsp["peak_block"](words, raw, 0)
    assert block.hold_samples == 2400
    assert block.decay_db_s == pytest.approx(149.96338)
    assert block.recovery_ms(12) == pytest.approx(130, abs=0.03)
    words[20], words[15] = words[15], words[20]
    with pytest.raises(ValueError, match="peak block"):
        dsp["peak_block"](words, raw, 0)


def test_peak_gain_and_asymptote_intersection():
    # Unity through -12 dB, then cap the output at -12 dB.
    gains = tuple(min(1, 10 ** ((-12 - n) / 20)) for n in range(-90, 7, 3))
    peak = dsp["Peak"](gains, 0, 100)
    assert peak.knee_db() == pytest.approx(-12)
    assert peak.gain_db(-100) == 0
    assert peak.gain_db(6) == pytest.approx(-18)
    assert peak.gain_db(-10.5) == pytest.approx(20 * math.log10((1 + gains[27]) / 2))


def test_band_replacement_and_edges():
    # Unity at Fs/4, zeros at DC and Nyquist, pole radius 0.5.
    coeff = (0.375, 0, -0.375, 0, -0.25)
    lo, hi, tau = dsp["band_specs"](coeff)
    for hz in (lo, hi):
        assert abs(dsp["response"](coeff, hz)) ** 2 == pytest.approx(0.5)
    assert tau == pytest.approx(1000 / (48000 * math.log(2)))
    wide = dsp["Peak"]((1.0,) * 33, 0, 100)
    band = dsp["Peak"]((0.5,) * 33, 0, 100)
    levels = dsp["tone_levels"]
    assert levels(-20, 0, wide, band, coeff) == (-20, -20)
    assert levels(-20, 12000, wide, band, coeff) == pytest.approx((-20, -26.0206))
    # Complex subtraction at a band edge differs from subtracting magnitudes.
    assert levels(-20, hi, wide, band, coeff)[1] == pytest.approx(-22.0412)
