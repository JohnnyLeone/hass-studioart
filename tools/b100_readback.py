"""Decode a candidate B100 held level and interpolation fraction. No device I/O."""

import argparse
from bisect import bisect_left, bisect_right
from functools import partial

if __package__:
    from . import b100_fixed as fx
else:
    import b100_fixed as fx


def recover_level(level_q19, fraction_q19):
    """Reconstruct a 5.23 envelope assuming V15's modeled 32-row scaling."""
    if not 0 <= level_q19 <= fx.ONE >> 4 or not 0 <= fraction_q19 < fx.ONE >> 4:
        raise ValueError("Capture outside normalized level or fraction range")
    # F = ((L * 32) mod 2^23) >> 4. F[4:1] holds the four lost bits.
    level = (level_q19 << 4) | ((fraction_q19 >> 1) & 15)
    if level > fx.ONE or ((level * 32) % fx.ONE) >> 4 != fraction_q19:
        raise ValueError("Inconsistent level and fraction captures")
    return level


def matching_peaks(level):
    """All raw input magnitude ranges compatible with a fresh or held peak."""
    # Each candidate is monotone. Include the magnitude of the most negative
    # 5.23 word and retain all ties, including the floor and ceiling.
    magnitudes = range(fx.LIMIT + 1)
    matches = {}
    for model in fx.LOG_MODELS:
        evaluate = partial(fx.log_level, model=model)
        first = bisect_left(magnitudes, level, key=evaluate)
        stop = bisect_right(magnitudes, level, key=evaluate)
        if first < stop:
            matches[model] = (first, stop - 1)
    return matches


def required_bits(level):
    """Reduce the observed table position L/2^18 to its smallest binary grid."""
    if not level:
        return 0
    trailing_zeros = (level & -level).bit_length() - 1
    return max(0, 18 - trailing_zeros)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("level", help="held level in 5.19 counts (decimal or 0xhex)")
    parser.add_argument("fraction", help="matching fraction in the same format")
    args = parser.parse_args()
    try:
        level = recover_level(int(args.level, 0), int(args.fraction, 0))
    except ValueError as exc:
        parser.error(str(exc))
    print(f"Candidate 5.23 envelope {level} (0x{level:07X})")
    print("Assuming a stable peak before decay and the modeled fraction layout")
    print(f"This table position requires {required_bits(level)} fractional bits")
    matches = matching_peaks(level)
    if not matches:
        print("No matching log model")
    for name, (low, high) in matches.items():
        magnitude = str(low) if low == high else f"{low}..{high}"
        print(f"{name} matches raw input magnitude {magnitude}")


if __name__ == "__main__":
    main()
