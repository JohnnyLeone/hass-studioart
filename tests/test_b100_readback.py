"""Offline tests for a possible 5.23 envelope reconstruction from two traps."""

import importlib
from pathlib import Path

import pytest


@pytest.fixture
def readback(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1] / "tools"))
    return importlib.import_module("b100_readback")


def test_recover_hidden_bits_and_table_boundaries(readback):
    for row in range(32):
        for offset in range(16):
            for fraction in (offset, (1 << 18) - 1 - offset):
                level = (row << 18) + fraction
                assert readback.recover_level(level >> 4, fraction << 1) == level
    assert readback.recover_level(524288, 0) == readback.fx.ONE


@pytest.mark.parametrize(
    "pair", [(-1, 0), (0, 524288), (0, 1), (0, 32), (524288, 2), (23963, 0)]
)
def test_inconsistent_captures(readback, pair):
    with pytest.raises(ValueError):
        readback.recover_level(*pair)


def test_preserve_ambiguous_and_unknown_peaks(readback):
    assert readback.matching_peaks(1) == {}
    assert readback.matching_peaks(0)["q32"] == (0, 362)
    tied = readback.matching_peaks(524288)
    assert set(tied) == set(readback.fx.LOG_MODELS)
    assert tied["q32"] == (512, 572)
    assert tied["ideal"] == (512, 512)
    assert readback.matching_peaks(readback.fx.ONE)["ideal"] == (
        1 << 24,
        readback.fx.LIMIT,
    )


def test_minimum_fraction_bits_for_one_observation(readback):
    for level in (0, 1 << 18, readback.fx.ONE):
        assert readback.required_bits(level) == 0
    assert readback.required_bits(383421) == 18
    assert readback.required_bits(383408) == 14
    assert readback.required_bits(361250) == 17


def test_local_v15_impulse_plateau(readback):
    sim = importlib.import_module("b100_sim")
    if not sim.IMAGE.is_file():
        pytest.skip("Optional private V15 image absent")
    image = sim.IMAGE.read_bytes()
    expected = {
        "ideal": (23963, 242554),
        "q46": (23963, 242550),
        "q32": (16384, 0),
        "frac14": (23963, 242528),
        "linear": (22578, 198212),
    }
    for name, pair in expected.items():
        level = readback.recover_level(*pair)
        bounds = (363, 443) if name == "q32" else (425, 425)
        assert readback.matching_peaks(level) == {name: bounds}
        for nearest in (False, True):
            for strict in (False, True):
                speaker = sim.B100(
                    image,
                    fixed=True,
                    log_model=name,
                    nearest=nearest,
                    strict_peak=strict,
                )
                wide = speaker.fixed.wide
                for i, x in enumerate(sim.stimulus("impulse", 33, -3.07, 2649)):
                    speaker.sample(x)
                    if i >= 328:
                        assert (wide.level >> 4, wide.fraction >> 4) == pair
                        assert wide.level == level
