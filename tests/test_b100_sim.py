"""Time-domain checks using synthetic parameters. No firmware or sound device."""

import cmath
import csv
import importlib
import json
import math
import sys
import wave
from pathlib import Path

import pytest


@pytest.fixture
def sim(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1] / "tools"))
    module = importlib.import_module("b100_sim")
    # Pass-through EQ and unity dynamics isolate the routing from the test filters.
    params = [0.0] * 1024
    for i in (0x02, 0x21):
        for offset in (0, 3, 8, 13):
            params[i + offset] = 1.0
    params[0] = params[1] = params[0x53] = 0.5
    params[0x15], params[0x14] = 1, 2
    params[0x43] = params[0x45] = params[0x58] = 0.125
    params[0x4B] = params[0x5A] = params[0x5B] = 1
    params[0x50] = params[0x51] = 0.5
    params[0x56] = params[0xAA] = -1
    params[0x7F:0x84] = [0.375, 0, -0.375, 0, -0.25]
    raw = tuple(round(v * 2**23) for v in params)
    volume = [0] + [50 * math.log10(v) for v in range(1, 101)]
    monkeypatch.setattr(module.dsp, "read_image", lambda _: ([], raw, volume))
    curve = module.dsp.Peak((1.0,) * 33, 2400, 150)
    monkeypatch.setattr(module.dsp, "peak_block", lambda *_: curve)
    return module


def test_peak_capture_hold_retrigger_and_decay(sim):
    detector = sim.Detector(sim.dsp.Peak((0.5,) * 33, 2400, 150))
    assert detector.step(0.5) == 0.25
    detector.step(0)
    assert detector.step(-1) == -0.5
    for _ in range(2400):
        detector.step(0)
    assert detector.level == 0
    for _ in range(3840):
        detector.step(0)
    assert detector.level == pytest.approx(-12)
    detector.step(0.8)
    assert detector.level == pytest.approx(20 * math.log10(0.8))


def test_crossover_impulse_and_phase(sim):
    # Evaluate the time response independently of the analytic section response.
    model = sim.B100(b"", sim.Settings(volume=100, phase=50))
    z = cmath.exp(-2j * math.pi * 50 / sim.FS)
    samples = [model.sample(wireless=float(i == 0)).phase_out for i in range(8000)]
    h = sum(x * z**i for i, x in enumerate(samples))
    assert abs(h) == pytest.approx(0.5, abs=0.01)
    assert cmath.phase(h) == pytest.approx(-math.pi / 2, abs=0.025)
    for code in range(101):
        hz = sim.cutoff(code)
        frequency, q, _ = sim.dsp.section(sim.lowpass(hz))
        assert frequency == pytest.approx(hz, abs=0.2)
        assert q == pytest.approx(0.707, abs=0.003)


def test_live_retune_preserves_history(sim):
    model = sim.B100(b"", tick=4)
    model.sample(1)
    model.configure(cross=70, phase=5, muted=True, volume=0)
    assert model.wireless.hz == 123
    assert model.sample().phase_out != 0
    assert model.wireless.mute == 0.875
    assert 0 < model.main < 0.6**2.5
    for _ in range(11):
        model.sample()
    assert model.wireless.phase == 5
    assert model.wireless.allpass.coefficients[0] < 1


def test_two_detectors_and_band_recombination(sim):
    # A synthetic 33 Hz resonator and two different limiter curves.
    model = sim.B100(b"", sim.Settings(volume=100, cross=70))
    k = math.tan(math.pi * 33 / sim.FS)
    d = 1 + k / 3.5 + k * k
    b = k / (3.5 * d)
    coeff = (b, 0, -b, 2 * (1 - k * k) / d, 2 * b - 1)
    model.band_filter = sim.Filter(coeff)

    def limiter(knee):
        gains = tuple(min(1, 10 ** ((knee - n) / 20)) for n in range(-90, 7, 3))
        return sim.Detector(sim.dsp.Peak(gains, 2400, 150))

    model.wide, model.band = limiter(-21), limiter(-33)
    # Compare one settled off-center tone with the complex response model.
    peaks = [0.0] * 3
    for i in range(24000):
        f = model.sample(math.sin(2 * math.pi * 40 * i / sim.FS))
        if i >= 18000:
            for j, x in enumerate((f.mixer, f.wide_out, f.output)):
                peaks[j] = max(peaks[j], abs(x))
    level, wide, output = (20 * math.log10(x) for x in peaks)
    expected = sim.dsp.tone_levels(level, 40, model.wide.curve, model.band.curve, coeff)
    assert (wide, output) == pytest.approx(expected, abs=0.02)
    assert f.wide_gain < 1 and f.band_gain < 1
    for _ in range(24000):
        f = model.sample()
    assert f.wide_gain == f.band_gain == 1
    assert abs(f.output) < 1e-8


def test_stereo_aux_and_shared_mixer(sim):
    model = sim.B100(b"", sim.Settings(volume=100, aux_volume=100, aux_cross=14))
    assert model.sample((1, -1), (0.25, -0.25)).output == 0
    f = model.sample((1, 1), (1, 1))
    assert f.wireless == pytest.approx(-model.trim * f.aux, rel=1e-8, abs=0)
    assert f.output == pytest.approx(f.mixer)
    assert f.inverted == -f.output
    model = sim.B100(b"", sim.Settings(master="S100", volume=100, aux_volume=0))
    assert model.sample(1, 1).wireless == pytest.approx(2 * f.wireless, abs=0, rel=1e-8)
    inverted = sim.B100(b"", sim.Settings(aux_cross=14, aux_volume=100, aux_phase=100))
    assert inverted.sample(aux=1).aux == -f.aux


def test_loudness_control_and_comparison(sim):
    def steady(volume, loudness, contour=True):
        model = sim.B100(
            b"", sim.Settings(volume=volume, loudness=loudness), contour=contour
        )
        for _ in range(5000):
            f = model.sample(1)
        return f

    plain = steady(20, False)
    enhanced = steady(20, True)
    flat = steady(20, True, False)
    assert enhanced.main_gain == pytest.approx(0.1)
    assert enhanced.loudness_control == pytest.approx(0.2**2.5 / 0.1)
    assert flat.wireless == pytest.approx(plain.wireless, abs=2**-23)
    assert abs(enhanced.wireless) > abs(plain.wireless)
    assert steady(40, True).wireless == steady(40, False).wireless
    assert steady(0, True).output == 0


def test_pcm_schedule_and_tail(sim, tmp_path, monkeypatch):
    def make_wav(name, width, length):
        path = tmp_path / name
        with wave.open(str(path), "wb") as stream:
            stream.setparams((2, width, 48000, 0, "NONE", ""))
            stream.writeframes(
                (1 << (8 * width - 2)).to_bytes(width, "little") * 2 * length
            )
        return str(path)

    events = tmp_path / "events.json"
    events.write_text(json.dumps([{"sample": 4, "volume": 0}]))
    trace = tmp_path / "trace.csv"
    out = tmp_path / "result.wav"
    argv = [
        "sim",
        "--image",
        __file__,
        "--wireless",
        make_wav("a.wav", 2, 16),
        "--aux",
        make_wav("b.wav", 4, 32),
        "--events",
        str(events),
        "--tail",
        "0.001",
        "--csv",
        str(trace),
        "--wav",
        str(out),
    ]
    monkeypatch.setattr(sys, "argv", argv)
    sim.main()
    with trace.open() as file:
        rows = list(csv.DictReader(file))
    assert len(rows) == 80
    assert float(rows[4]["main_gain"]) < float(rows[3]["main_gain"])
    assert float(rows[16]["radio_in"]) == 0 and float(rows[16]["aux_in"]) == 0.5
    with sim.wav_source(out) as (samples, count):
        assert count == 80
        assert list(samples) == pytest.approx(
            [float(r["output"]) for r in rows], abs=2**-23
        )
    with pytest.raises(SystemExit):
        sim.main()  # Exclusive creation protects existing results.


def test_reference_compares_both_ports_exactly(sim, tmp_path, monkeypatch, capsys):
    reference = tmp_path / "reference.wav"
    model = sim.B100(b"")
    words = [model.sample(x).pcm for x in sim.stimulus("burst", 33, -1, 4800)]
    argv = [
        "sim",
        "--image",
        __file__,
        "--seconds",
        "0.1",
        "--reference",
        str(reference),
    ]
    monkeypatch.setattr(sys, "argv", argv)

    def write(frames, width=3):
        with wave.open(str(reference), "wb") as stream:
            stream.setparams((2, width, sim.FS, 0, "NONE", ""))
            stream.writeframes(
                b"".join(
                    v.to_bytes(width, "little", signed=True)
                    for pair in frames
                    for v in pair
                )
            )

    write(words)
    sim.main()
    assert capsys.readouterr().out.count("matched 4800/4800") == 2
    words[4096] = (words[4096][0], words[4096][1] + 1)
    write(words)
    with pytest.raises(SystemExit) as exc:
        sim.main()
    assert exc.value.code == 1
    result = capsys.readouterr().out
    assert "Port 1 matched 4800/4800" in result
    assert "Port 2 matched 4799/4800" in result
    assert "First mismatch at sample 4096, maximum error 1 LSB" in result
    for data, width in [(words[:-1], 3), (words, 4)]:
        write(data, width)
        with pytest.raises(SystemExit) as exc:
            sim.main()
        assert exc.value.code == 2


def test_invalid_controls(sim, tmp_path):
    for invalid in (
        {"volume": False},
        {"phase": 101},
        {"gain_db": 13},
        {"master": "B100"},
    ):
        with pytest.raises(ValueError):
            sim.Settings(**invalid)
    path = tmp_path / "bad.json"
    path.write_text('[{"sample":1},{"sample":1}]')
    with pytest.raises(ValueError):
        sim.schedule(path, sim.Settings(), 2)
