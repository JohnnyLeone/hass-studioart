"""Inspect the DSP programs in a local A100 V44 controller image.

Reads the private ``A100_ATMEL_host.bin`` carved from the update file (see
docs/HARDWARE.md, "A100 DSP chip and programs"). Uses the word and parameter
helpers from ``b100_dsp.py``. Standard library only. Never contacts a speaker.
"""

import argparse
import hashlib
import math
import runpy
import struct
from pathlib import Path

_B100 = runpy.run_path(str(Path(__file__).with_name("b100_dsp.py")))
decode, fixed, response, section = (
    _B100[name] for name in ("decode", "fixed", "response", "section")
)
Peak = _B100["Peak"]

V44 = "21ed2460b3a6e0258c3a24fc7980bb83f867990a52a4449470bb93ee1aa51803"
BASE = 0x2800  # load address of the application image
# name: (program address, program bytes, parameter address, parameter bytes)
PROGRAMS = {
    "DSP20E": (0x1C240, 0x12FC, 0x1BC34, 0x60C),
    "DSP21E": (0x1DB60, 0x1054, 0x1D6C8, 0x498),
}
# One series section on the ADAU1761-family core: two feedback pairs in
# double precision, three input samples, then the output stores.
OPS = (0x2000, 0x2200, 0x3400, 0x2200, 0x2200, 0x2200, 0x2200, 0xE200, 0xF200)
# Level-dependent bands: (band filter parameter starts, band weight, table).
BANDS = {
    "DSP20E": [((194,), 0.631, 210), ((292,), 1.0, 302)],
    "DSP21E": [((189, 199), 1.0, 209)],
}
MAIN = {"DSP20E": range(69, 125, 5), "DSP21E": range(69, 120, 5)}


def load(image: bytes, name: str):
    """Return decoded words, raw parameter words and 5.23 values."""
    prog, plen, par, qlen = PROGRAMS[name]
    words = decode(image[prog - BASE : prog - BASE + plen])
    raw = struct.unpack_from(f">{qlen // 4}I", image, par - BASE)
    return words, raw, [fixed(v) for v in raw]


def biquads(words, count: int):
    """Yield (pc, first parameter, source, destination) for each section."""
    for pc in range(len(words) - len(OPS) + 1):
        block = words[pc : pc + len(OPS)]
        if tuple(w.operation for w in block) != OPS:
            continue
        p = block[4].operand
        if p + 5 > count or [w.operand - p for w in block[:7]] != [3, 4, 3, 4, 0, 1, 2]:
            continue
        yield pc, p, block[4].data, block[7].data


def tables(raw, params):
    """Find 33-entry gain tables followed by hold and decay words."""
    for start in range(len(raw) - 35):
        hold, decay = raw[start + 33], params[start + 34]
        gains = params[start : start + 33]
        if 1000 < hold < 2000 and 0 < decay < 1e-4 and all(0 < g < 20 for g in gains):
            yield start, Peak(tuple(gains), hold, decay * 96 * 48_000)


def level_response(name, params, raw, frequency: float, detector_db: float | None):
    """Main EQ times each band recombination at a settled detector level.

    ``detector_db`` None gives the static EQ alone. The model assumes
    ``x - w*band + gain*w*band`` per band, as the program's mix weights show.
    """
    h = 1
    for p in MAIN[name]:
        h *= response(params[p : p + 5], frequency)
    if detector_db is None:
        return h
    for filters, weight, start in BANDS[name]:
        band = weight
        for p in filters:
            band *= response(params[p : p + 5], frequency)
        peak = Peak(tuple(params[start : start + 33]), raw[start + 33], 1)
        gain = 10 ** (peak.gain_db(detector_db) / 20)
        h *= 1 + (gain - 1) * band
    return h


def report(image: bytes) -> None:
    if hashlib.sha256(image).hexdigest() != V44:
        raise ValueError("Expected the carved 243,028-byte A100 V44 controller image")
    freqs = (30, 40, 50, 63, 80, 100, 125, 160, 200, 315, 500, 1000, 5000, 10000)
    for name in PROGRAMS:
        words, raw, params = load(image, name)
        print(f"{name}: {len(words)} words, {len(params)} parameters")
        print("  PC    Param  Signal          Pole Hz  Pole Q  dB at pole")
        for pc, p, src, dst in biquads(words, len(params)):
            hz, q, db = section(params[p : p + 5])
            signal = f"D{src:03X} -> D{dst:03X}"
            print(f"  {pc:4}  P{p:<4} {signal}  {hz:8.1f}  {q:6.2f}  {db:+6.2f}")
        print("  Gain tables (dB at detector level)")
        for start, peak in tables(raw, params):
            curve = " ".join(
                f"{lv:+d}:{peak.gain_db(lv):+.1f}" for lv in (-60, -36, -24, -12, 0)
            )
            print(
                f"  P{start}-{start + 32}  hold {peak.hold_samples / 48:.1f} ms  "
                f"decay {peak.decay_db_s:.1f} dB/s  {curve}"
            )
        print("  Response relative to 1 kHz (settled detectors, model)")
        print("  Hz     " + " ".join(f"{f:>6}" for f in freqs))
        for label, level in (("EQ", None), ("quiet", -60.0), ("loud", 0.0)):
            ref = abs(level_response(name, params, raw, 1000, level))
            row = (
                20 * math.log10(abs(level_response(name, params, raw, f, level)) / ref)
                for f in freqs
            )
            print(f"  {label:6} " + " ".join(f"{v:+6.1f}" for v in row))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path, help="A100_ATMEL_host.bin")
    args = parser.parse_args()
    try:
        report(args.image.read_bytes())
    except (OSError, ValueError) as error:
        parser.error(str(error))
