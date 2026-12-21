"""Check operand alignment independently of the private controller images."""

import importlib
from pathlib import Path
from types import SimpleNamespace

import pytest


@pytest.fixture
def rom(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1] / "tools"))
    return importlib.import_module("sigma_rom")


def word(op, operand=0):
    return SimpleNamespace(operation=op, operand=operand)


def test_align_preserves_conditions_and_ignores_log_scheduling(rom):
    sub = [word(0xF601), word(0x2009, 0x108), word(1), word(0xE227)]
    main = [word(0x2008, 0x508), word(0xF600), word(0xE227)]
    assert rom.aligned_operands(sub, main) == {(0x108, 0x508): 1}
    with pytest.raises(ValueError, match="Different operations"):
        rom.aligned_operands(sub, [*main[:-1], word(0xE226)])
    with pytest.raises(ValueError, match="Unmatched ROM"):
        rom.aligned_operands(sub, [word(0x2008, 0x509), *main[1:]])
    with pytest.raises(ValueError):
        rom.aligned_operands(sub, main[:-1])


def test_observed_constants_only(rom):
    assert rom.ROM[0x108] == rom.ROM[0x508] == 8388608
    assert rom.ROM[0x11A] == rom.ROM[0x51A] == 32
    assert rom.ROM[0x518] == 128
    assert rom.ROM[0x51F] == 1
    assert 0x513 not in rom.ROM and 0x11F not in rom.ROM
    with pytest.raises(ValueError, match="V44"):
        rom.compare(b"", b"")


@pytest.mark.parametrize("variant,unity", [(0, 0x508), (1, 0x108)])
def test_log_requires_matching_input_pair_and_delayed_store(rom, variant, unity):
    def op(code, data, operand=0):
        return SimpleNamespace(operation=code + variant, data=data, operand=operand)

    program = [
        op(0xE200, 3),
        op(0xF200, 2),
        op(0x2000, 2, unity + 2),
        op(0x3400, 3, unity + 2),
        *[op(0, 0)] * variant,
        op(0x8200, 0x1FFE - variant, unity),
        op(0x2008, 8, unity),
        op(0xE200, 9),
        op(0xF600, 7),
    ]
    assert rom.log_sites(program) == {4 + variant: 7}
    with pytest.raises(ValueError, match="Truncated"):
        rom.log_sites(program[:-1])
    with pytest.raises(ValueError, match="Unexpected"):
        rom.log_sites([*program[:-2], program[-1], program[-2]])
    program[2].data = 3
    with pytest.raises(ValueError, match="Unexpected"):
        rom.log_sites(program)


def test_local_controller_pair(rom):
    if not (rom.A100.is_file() and rom.B100.is_file()):
        pytest.skip("Optional private controller images absent")
    uses, pairs, frequency, rate, logs = rom.compare(
        rom.B100.read_bytes(), rom.A100.read_bytes()
    )
    assert logs == {
        "B100": {459: 0xCF, 513: 0xE5},
        "DSP20E": {617: 0x8E4, 721: 0x90E, 770: 0x90E, 845: 0x90E, 894: 0x90E},
        "DSP21E": {599: 0x8D8, 709: 0x906, 758: 0x906},
        "DSPTE": {},
    }
    assert pairs == {
        (0x108, 0x508): 100,
        (0x10A, 0x50A): 12,
        (0x10D, 0x50D): 2,
        (0x114, 0x514): 2,
        (0x11A, 0x51A): 8,
    }
    assert uses["B100"][0x113] == 9
    assert uses["DSPTE"] == {0x508: 26, 0x51F: 2}
    assert frequency == pytest.approx(880, abs=0.001)
    assert rate == rom.ROM[0x114]


def test_loudness_step_separates_rom_candidates(rom, monkeypatch):
    if not rom.B100.is_file():
        pytest.skip("Optional private V15 image absent")
    sim = importlib.import_module("b100_sim")
    image = rom.B100.read_bytes()
    settings = sim.Settings(volume=20, loudness=True)

    def step():
        model = sim.B100(image, settings, fixed=True)
        assert model.fixed.capture(model.sample()).weight_q19 == 182079
        model.configure(volume=40)
        for _ in range(480):
            frame = model.sample()
        return model.fixed.capture(frame)[:3]

    assert step() == (141398, 269495, 196813)
    with monkeypatch.context() as context:
        context.setitem(rom.ROM, 0x10D, 1 << 17)
        assert step() == (141398, 266401, 194554)
    with monkeypatch.context() as context:
        context.setitem(rom.ROM, 0x114, 1 << 10)
        assert step() == (118288, 247287, 191495)
