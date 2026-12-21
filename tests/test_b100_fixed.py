"""Integer kernel tests and optional regression checks against a local V15 image."""

import importlib
import math
from pathlib import Path
from types import SimpleNamespace

import pytest


@pytest.fixture
def sim(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1] / "tools"))
    return importlib.import_module("b100_sim")


def test_output_clipper_is_separate_from_data_stores(sim):
    fx = sim.fx
    one = fx.ONE
    alu = fx.Arithmetic()
    wrap = fx.Arithmetic(wrap=True)
    assert fx.pcm(alu.store(2 * one**2)) == one - 1
    assert fx.pcm(alu.store(-2 * one**2)) == -one
    assert alu.overflows == 0
    bound = 16 * one
    for word, clipped, wrapped in (
        (bound - 1, bound - 1, bound - 1),
        (bound, bound - 1, -bound),
        (-bound, -bound, -bound),
        (-bound - 1, -bound, bound - 1),
    ):
        assert alu.store(word * one) == clipped
        assert wrap.store(word * one) == wrapped
    assert alu.overflows == wrap.overflows == 2
    assert alu.store(-1) == -1
    assert fx.Arithmetic(nearest=True).store(-1) == 0
    assert fx.level_word(-20) == 838860
    assert fx.level_word(0, 0.17) == 1426063


def test_capture_discards_four_bits_before_pcm_clipping(sim):
    fx = sim.fx
    core = SimpleNamespace(
        loud=SimpleNamespace(ram={0xA4: 15, 0xB7: 16}, weight=31),
        wide=SimpleNamespace(level=32),
        band=SimpleNamespace(level=47),
    )
    frame = SimpleNamespace(mixer=-17 / fx.ONE, output=1.5)
    assert fx.Fixed.capture(core, frame) == (0, 1, 1, 2, 2, -2, 786432)


def test_filter_keeps_low_word_and_slew_accumulates(sim):
    fx = sim.fx
    section = fx.Section(fx.Arithmetic(), sim.Filter((0.5, 0.5, 0, 0.5, 0)))
    assert section.step(1) == 0
    assert section.step(3) == 2
    assert section.step(0) == 2
    assert section.step(0) == 1
    assert section.y1 == 21 * fx.ONE // 16
    slew = fx.Slew(0, fx.ONE >> 12)
    for _ in range(4095):
        assert slew.step(1) == 0
    assert slew.step(1) == 1


def test_log_knots_and_symmetry(sim):
    fx = sim.fx
    assert fx.log_level(0) == 0
    assert fx.log_level(2 * fx.ONE) == fx.log_level(fx.LIMIT) == fx.ONE
    for x in (1, 255, 256, 257, 512, 6999, 1234567, fx.ONE, fx.ONE + 17):
        target = math.floor((math.log2(x) - 8) * (1 << 19))
        assert fx.log_level(-x) == fx.log_level(x) == max(0, target)


def test_log_precision_across_table(sim):
    fx = sim.fx
    for i in range(8193):
        x = round(256 * 2 ** (i / 512))
        target = math.floor((math.log2(x) - 8) * (1 << 19))
        assert fx.log_level(x) == target
        assert fx.log_level(x, "frac14") == target & ~15
        assert 0 <= target - fx.log_level(x, "q46") <= 6
    for model in fx.LOG_MODELS:
        for n in range(17):
            assert fx.log_level(-(256 << n), model) == n << 19
        assert fx.log_level(0, model) == 0
        assert fx.log_level(fx.LIMIT, model) == fx.ONE
    with pytest.raises(ValueError, match="require --fixed"):
        sim.B100(b"", log_model="q46")


def detector_with_hold(sim, hold, strict=False, log_model="ideal"):
    # Synthetic timing program with selectable hold and V15 decay.
    fx = sim.fx
    w = sim.dsp.Word
    program = [w(0, 0, 1)] * 44
    program[11] = w(7, 0, 0xF601)
    program[12:26] = [
        w(2, 0x108, 0x2009),
        w(3, 0, 0xE201),
        w(0, 0x108, 0x2001),
        w(0x1FFE, 0x222, 0x2267),
        w(1, 0, 0xE201),
        w(7, 0x108, 0x2249),
        w(7, 0x108, 0x2001),
        w(1, 0, 0xE227),
        w(0x1FFE, 0x221, 0x2001),
        w(3, 0, 0xE227),
        w(0, 0, 1),
        w(3, 0x108, 0x2009),
        w(0x1FFF, 0x108, 0x2241),
        w(3, 0, 0xE226),
    ]
    program[26] = w(1, 0x11A, 0x2001)
    program[34] = w(0, 0x200, 0xA101)
    params = [fx.ONE] * 30 + [fx.ONE // 2] * 3 + [hold, 273]
    return fx.Peak(fx.Arithmetic(), program, params, 0, strict, log_model)


@pytest.mark.parametrize("strict,first_drop", [(False, 6), (True, 4)])
def test_detector_conditional_stores(sim, strict, first_drop):
    fx = sim.fx
    detector = detector_with_hold(sim, 4, strict)
    for i in range(first_drop + 1):
        x = fx.ONE if i == 0 else -fx.ONE if i == 2 else 0
        assert detector.step(x) == x // 2
        assert detector.level == (30 << 18) - (273 if i == first_drop else 0)
    detector.step(2 * fx.ONE)
    assert detector.remaining == 3 and detector.level == fx.ONE


def test_log_precision_from_two_projected_envelope_reads(sim):
    for model, expected in {
        "ideal": (2948, 184, 167),
        "q46": (2943, 183, 166),
        "q32": (0, 0, 0),
        "frac14": (2944, 184, 166),
        "linear": (2052, 128, 111),
    }.items():
        detector = detector_with_hold(sim, 2400, log_model=model)
        detector.step(257)
        before = detector.measured, detector.level >> 4
        for _ in range(2400):
            detector.step(0)
        assert (*before, detector.level >> 4) == expected


def test_log_quantization_can_retrigger_hold(sim):
    for model, remaining in (("ideal", 2398), ("frac14", 2399)):
        detector = detector_with_hold(sim, 2400, log_model=model)
        detector.step(-247369)
        detector.step(-247367)
        assert detector.remaining == remaining
        assert (detector.measured == detector.level) == (model == "frac14")


def test_loudness_multiply_and_complement(sim):
    fx = sim.fx
    w = sim.dsp.Word
    words = [w(0, 0, 1)] * 362
    words[358] = w(0xBC, 0x114, 0x2201)
    # A reduced, single-branch mix with a unity contour filter.
    words.extend(
        [
            w(0xB9, 0x108, 0x2001),
            w(0xA4, 0, 0xE201),
            w(0xB6, 0, 0xC001),
            w(0xB6, 0x7FF, 0x2241),
            w(0xA5, 0, 0xE201),
            w(0xB6, 0x108, 0x2001),
            w(0xA5, 0x10D, 0x2201),
            w(0xB7, 0, 0xE201),
            w(0x1FFE, 0x108, 0x4001),
            w(0xA4, 0x108, 0x2449),
            w(0x1FFD, 0x108, 0x2027),
            w(0xA7, 0, 0xE201),
            w(0xA4, 0, 0xC001),
            w(0x8E, 0x7FF, 0x2001),
            w(0xB7, 0x108, 0x4001),
            w(0xA5, 0, 0xE401),
            w(0xA5, 0, 0xC001),
            w(0xA7, 0x7FF, 0x4001),
            w(0xA5, 0, 0xE401),
            w(0xA5, 0, 0xC001),
            w(0xB4, 0x7FF, 0x2201),
            w(0xBE, 0, 0xE201),
        ]
    )
    block = fx.Loudness(fx.Arithmetic(), words, [], fx.ONE // 4, True)
    block.ram[0xB4] = fx.ONE
    assert block.step(fx.ONE, fx.ONE // 4) == 5 * fx.ONE // 8
    assert block.weight == 3 * fx.ONE // 8
    block.contour = False
    assert block.step(fx.ONE, fx.ONE // 4) == fx.ONE // 4
    block.step(0, fx.ONE)
    assert block.ram[0xB7] == fx.ONE // 2 + 48


def test_local_log_models_in_default_burst(sim):
    if not sim.IMAGE.is_file():
        pytest.skip("Optional private V15 image absent")
    image = sim.IMAGE.read_bytes()
    for model, expected in {
        "ideal": [4067, 112903],
        "q46": [4066, 112903],
        "q32": [0, 112765],
        "frac14": [4067, 112902],
        "linear": [3076, 112309],
    }.items():
        speaker = sim.B100(image, fixed=True, log_model=model)
        readings = []
        for i, x in enumerate(sim.stimulus("burst", 33, -1, sim.FS)):
            frame = speaker.sample(x)
            if i in (316, 3774):
                readings.append(speaker.fixed.capture(frame).wide_level_q19)
            if i == 3774:
                break
        assert readings == expected


def test_local_v15_integer_regression(sim):
    if not sim.IMAGE.is_file():
        pytest.skip("Optional private V15 image absent")
    image = sim.IMAGE.read_bytes()
    model = sim.B100(image, sim.Settings(volume=20, loudness=True), fixed=True)
    frame = model.sample()
    assert frame.pcm == (0, 0)
    assert model.fixed.loud.weight == 2913272
    assert model.fixed.capture(frame)[:3] == (93787, 221746, 182079)
    model.configure(volume=60, loudness=False, cross=59, master="S100")
    assert model.sample().main_gain > 0.1
    model = sim.B100(
        image, sim.Settings(master="S100", cross=59, loudness=True), fixed=True
    )
    clipped = 0
    for x in sim.stimulus("burst", 33, -1, sim.FS):
        frame = model.sample(x)
        if abs(frame.output) > 1:
            assert sorted(frame.pcm) == [-8388608, 8388607]
            clipped += 1
    assert clipped == 231
    assert model.fixed.alu.overflows == 0
