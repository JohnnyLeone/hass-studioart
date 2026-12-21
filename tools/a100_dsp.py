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


def table_gain_db(gains, level: float) -> float:
    """Interpolate linear gain on the 3 dB grid from -90 dB, any table length."""
    position = min(len(gains) - 1.0, max(0.0, (level + 90) / 3))
    i = min(len(gains) - 2, int(position))
    a, b = gains[i : i + 2]
    return 20 * math.log10(a + (position - i) * (b - a))


def tables(words, raw, params):
    """Locate gain tables from the program: decay operand and indexed reads.

    Each detector block reads its decay word with operation 0x2267 and then
    indexes the table with 0xA100 at the table start and start + 1. The table
    ends just before the hold word, which precedes the decay word.
    """
    starts = sorted({w.operand for w in words if w.operation == 0xA100})
    for pc, word in enumerate(words):
        if word.operation != 0x2267:
            continue
        pairs = [s for s in starts if s + 1 in starts and s + 1 < word.operand - 1]
        if not pairs:
            continue
        start = max(pairs)
        gains = tuple(params[start : word.operand - 1])
        hold = raw[word.operand - 1]
        yield pc, start, gains, hold, params[word.operand] * 96 * 48_000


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
        gain = 10 ** (table_gain_db(params[start : start + 33], detector_db) / 20)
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
        print("  Detector tables: gain in dB at detector level (3 dB grid from -90)")
        for pc, start, gains, hold, decay in tables(words, raw, params):
            levels = (-60, -36, -24, -18, -12, 0, 12, 24)
            curve = " ".join(
                f"{lv:+d}:{table_gain_db(gains, lv):+.1f}" for lv in levels
            )
            print(
                f"  PC {pc}  P{start}-{start + len(gains) - 1} ({len(gains)} entries)  "
                f"hold {hold / 48:.1f} ms  decay {decay:.1f} dB/s  {curve}"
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
