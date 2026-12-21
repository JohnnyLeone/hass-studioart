"""Inspect a local B100 V15 MCU image. See docs/HARDWARE.md for the inferred fields."""

import argparse
import cmath
import hashlib
import math
import struct
from pathlib import Path
from typing import NamedTuple

V15 = "6d086f240585d466c49d1841c6f46cf8a2521be4eda8b30bea60998dd9cff2b3"
FS = 48_000


class Word(NamedTuple):
    data: int
    operand: int
    operation: int


def decode(program: bytes) -> list[Word]:
    """Split 40-bit words without assigning meanings to unknown operations."""
    words = []
    for (raw,) in struct.iter_unpack(">5s", program):
        value = int.from_bytes(raw, "big")
        words.append(Word(value >> 27, (value >> 16) & 0x7FF, value & 0xFFFF))
    return words


def fixed(raw: int) -> float:
    """Signed 5.23, ignoring the upper four container bits."""
    return ((raw + (1 << 27)) % (1 << 28) - (1 << 27)) / (1 << 23)


def biquads(words: list[Word]):
    """Recognize the repeated double-precision section and yield its signal edges."""
    ops = (0x2001, 0x2201, 0x3401, 0x2201, 0x2201, 0x2201, 0x2201, 1, 0xE201, 0xF201)
    for pc in range(len(words) - len(ops) + 1):
        block = words[pc : pc + len(ops)]
        if tuple(w.operation for w in block) != ops:
            continue
        param = block[4].operand
        if not 0x200 <= param <= 0x2FB:
            continue
        if [w.operand - param for w in block[:7]] != [3, 4, 3, 4, 0, 1, 2]:
            continue
        src, dst = block[4].data, block[8].data
        if [w.data for w in block[:7]] == [
            dst + 2,
            dst + 1,
            dst - 1,
            dst - 2,
            src,
            src - 1,
            src - 2,
        ]:
            yield pc, param - 0x200, src, dst


def response(coefficients, frequency: float) -> complex:
    """Complex biquad response with SigmaDSP feedback signs."""
    b0, b1, b2, a1, a2 = coefficients
    z = cmath.exp(-2j * math.pi * frequency / FS)
    return (b0 + b1 * z + b2 * z**2) / (1 - a1 * z - a2 * z**2)


def section(coefficients):
    """Return pole frequency, pole Q and magnitude there, with positive feedback."""
    a1, a2 = coefficients[3:]
    k = math.sqrt((1 - a2 - a1) / (1 - a2 + a1))
    frequency = FS / math.pi * math.atan(k)
    q = math.sqrt((1 - a2) ** 2 - a1**2) / (2 * (1 + a2))
    return frequency, q, 20 * math.log10(abs(response(coefficients, frequency)))


class Peak(NamedTuple):
    """Model of the SigmaStudio lower-range mono peak block at 48 kHz."""

    gains: tuple[float, ...]
    hold_samples: int
    decay_db_s: float

    def gain(self, level: float) -> float:
        """Interpolate linear gain on the nominal 3 dB grid."""
        position = min(32.0, max(0.0, (level + 90) / 3))
        i = min(31, int(position))
        a, b = self.gains[i : i + 2]
        return a + (position - i) * (b - a)

    def gain_db(self, level: float) -> float:
        return 20 * math.log10(self.gain(level))

    def knee_db(self) -> float:
        """Intersect the low-level line with the last point's output level."""
        slope = (self.gain_db(-60) - self.gain_db(-90)) / 30
        return (6 + self.gain_db(6) - self.gain_db(-90) - 90 * slope) / (1 + slope)

    def recovery_ms(self, drop_db: float) -> float:
        """Time for a held detector level to fall by drop_db with no retrigger."""
        return 1000 * (self.hold_samples / FS + drop_db / self.decay_db_s)


def peak_block(words: list[Word], raw: tuple[int, ...], pc: int) -> Peak:
    """Resolve the two indexed reads and timing operands relative to the block."""
    start = words[pc + 34].operand - 0x200
    if not (
        0 <= start <= len(raw) - 35
        and words[pc + 34].operation == 0xA101
        and words[pc + 32] == Word(0, 0x201 + start, 0xA101)
        and words[pc + 20] == Word(0x1FFE, 0x200 + start + 33, 0x2001)
        and words[pc + 15] == Word(0x1FFE, 0x200 + start + 34, 0x2267)
    ):
        raise ValueError(f"Unexpected peak block at PC {pc}")
    gains = tuple(fixed(v) for v in raw[start : start + 33])
    return Peak(gains, raw[start + 33], fixed(raw[start + 34]) * 96 * FS)


def tone_levels(level, frequency, wide, band, coefficients):
    """Steady sine at DC7. Recombine the filtered branch with its phase intact."""
    wide_out = level + wide.gain_db(level)
    h = response(coefficients, frequency)
    if not h:
        return wide_out, wide_out
    band_in = wide_out + 20 * math.log10(abs(h))
    gain = 10 ** (band.gain_db(band_in) / 20)
    return wide_out, wide_out + 20 * math.log10(abs(1 + (gain - 1) * h))


def band_specs(coefficients):
    """Half-power edges and pole decay of the V15 constant-peak band-pass."""
    center, q, _ = section(coefficients)
    k = math.tan(math.pi * center / FS)
    ratio = math.hypot(1, 0.5 / q) + 0.5 / q
    low = FS / math.pi * math.atan(k / ratio)
    high = FS / math.pi * math.atan(k * ratio)
    tau_ms = -1000 / (FS * math.log(math.sqrt(-coefficients[4])))
    return low, high, tau_ms


def dynamics_report(words, raw):
    wide, band = (peak_block(words, raw, pc) for pc in (451, 505))
    coefficients = [fixed(v) for v in raw[0x7F:0x84]]
    center, q, _ = section(coefficients)
    low, high, tau = band_specs(coefficients)
    print(f"Band center {center:.2f} Hz, Q {q:.3f}, half power {low:.2f}-{high:.2f} Hz")
    print(f"Band filter ring-down time constant {tau:.2f} ms")
    for label, block in (("Broadband", wide), ("Band", band)):
        print(
            f"{label}: estimated knee {block.knee_db():+.2f} dB, "
            f"hold {block.hold_samples * 1000 / FS:g} ms, "
            f"decay {block.decay_db_s:.2f} dB/s, "
            f"12 dB detector drop including hold {block.recovery_ms(12):.1f} ms"
        )
    print("Independent tables, dB relative to digital unity")
    print("Input  Wide gain  Wide out  Band gain  Band out")
    for level in range(-90, 7, 3):
        a, b = wide.gain_db(level), band.gain_db(level)
        print(f"{level:5} {a:10.2f} {level + a:9.2f} {b:10.2f} {level + b:9.2f}")
    print("Modeled steady tone at band center, dB before output clipping")
    print("  DC7      DD6   Output")
    for level in (-60, -45, -36, -33, -30, -24, -18, -12, -6, 0):
        after, final = tone_levels(level, center, wide, band, coefficients)
        print(f"{level:5} {after:8.2f} {final:8.2f}")


def loudness(table_value: float, enabled: bool) -> tuple[float, float]:
    """P57 and P52 in dB for nonzero volume, before rounding to fixed point."""
    if not enabled:
        return table_value - 100, -math.inf
    if 30 <= table_value < 80:
        return -20, table_value - 80
    return table_value - 100, 0


def read_image(image: bytes):
    """Return decoded instructions, raw parameters and the MCU volume table."""
    # V15 loader at 0x0800A5A8. Offsets and volume logic are build-specific.
    if hashlib.sha256(image).hexdigest() != V15:
        raise ValueError("Expected the extracted 46,120-byte B100 V15 MCU image")
    words = decode(image[0x8798:0x9B98])
    raw = struct.unpack_from(">1024I", image, 0x9B98)
    return words, raw, struct.unpack_from("<101f", image, 0xABB0)


def service_table(image: bytes):
    """Follow the dispatch and HELP literals in a verified V15 image."""
    base = 0x08004000
    dispatch = struct.unpack_from("<I", image, 0x08005540 - base)[0]
    help_table = struct.unpack_from("<I", image, 0x080073B8 - base)[0]
    if dispatch != help_table:
        raise ValueError("Dispatcher and HELP tables differ")
    offset = dispatch - base
    entries = []
    while True:
        name, _, handler = struct.unpack_from("<III", image, offset)
        if not handler:
            return entries
        command = image[name - base : image.index(b"\0", name - base)].decode("ascii")
        entries.append((command, handler & ~1))
        offset += 12


def report(
    image: bytes, trace: bool, dynamics: bool = False, service: bool = False
) -> None:
    words, raw, volumes = read_image(image)
    if service:
        entries = service_table(image)
        print(f"V15 dispatcher and HELP share {len(entries)} commands")
        for command, handler in entries:
            print(f"0x{handler:08X}  {command}")
    if dynamics:
        dynamics_report(words, raw)
    if (service or dynamics) and not trace:
        return
    params = [fixed(v) for v in raw]
    print("PC   Param  Signal      Pole Hz  Pole Q   dB at pole (boot coefficients)")
    for pc, start, src, dst in biquads(words):
        hz, q, db = section(params[start : start + 5])
        print(
            f"{pc:3}   P{start:02X}    D{src:02X} -> D{dst:02X}  "
            f"{hz:7.2f}  {q:6.3f}   {db:+6.2f}"
        )
    print("Master selector inputs (before wireless EQ)")
    for pc in (71, 73):
        src = words[pc].data
        store = words.index(Word(src, 0, 0xE201), 0, pc)
        index = words[store - 1].operand - 0x200
        db = 20 * math.log10(params[index])
        print(f"P{index:02X} -> D{src:02X} -> D{words[pc + 1].data:02X}  {db:+.2f} dB")
    print("Loudness on, control values in dB (not the resulting acoustic gain)")
    print("Volume     P57      P52")
    for v in (1, 3, 4, 10, 20, 30, 39, 40, 50, 100):
        main, contour = loudness(volumes[v], True)
        print(f"{v:6}  {main:7.2f}  {contour:7.2f}")
    if trace:
        print("PC   Data  Operand  Operation  Parameter (boot value)")
        for pc, (data, operand, op) in enumerate(words):
            if (data, operand, op) == (0, 0, 1):
                continue
            ref = ""
            if operand in (0x27D, 0x2A5):
                i = operand - 0x200
                ref = f"P{i:02X} {raw[i]} samples"
            elif 0x200 <= operand <= 0x2AA:
                i = operand - 0x200
                ref = f"P{i:02X} {params[i]:.9g}"
            print(f"{pc:3}  {data:04X}  {operand:03X}      {op:04X}       {ref}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument(
        "--service", action="store_true", help="list V15 shell handlers offline"
    )
    parser.add_argument(
        "--dynamics", action="store_true", help="show peak curves and timing"
    )
    parser.add_argument(
        "--trace", action="store_true", help="list non-padding DSP words"
    )
    args = parser.parse_args()
    try:
        report(args.image.read_bytes(), args.trace, args.dynamics, args.service)
    except (OSError, ValueError) as error:
        parser.error(str(error))
