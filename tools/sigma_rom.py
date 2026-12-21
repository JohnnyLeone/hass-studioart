"""Compare candidate constant ROM operands in local B100 V15 and A100 V44 images."""

import argparse
import hashlib
from collections import Counter
from pathlib import Path

FW = Path(__file__).resolve().parents[1] / "fw"
B100 = FW / "b100/B100_V15_firmware.bin"
A100 = FW / "host-images/A100_ATMEL_host.bin"

# Hypothesis: unity at slot 08, one raw 5.23 count at 1F, halving at each
# step. Include only addresses actually seen on the respective chips.
ROM = {
    address: 1 << (0x1F - (address & 0xFF))
    for address in (
        0x108,
        0x10A,
        0x10D,
        0x113,
        0x114,
        0x11A,
        0x507,
        0x508,
        0x50A,
        0x50C,
        0x50D,
        0x514,
        0x518,
        0x51A,
        0x51F,
    )
}


def aligned_operands(b100, a100):
    """Match arithmetic in order. Preserve predicate bits, including E226 vs E227."""

    def active(words):
        for w in words:
            op = w.operation
            # Idle slots and the separately scheduled log result store.
            if (op & ~1) in (0, 0xF600):
                continue
            yield (op if op & 0x20 else op & ~1), w.operand

    pairs = Counter()
    for (op, b), (other, a) in zip(active(b100), active(a100), strict=True):
        if op != other:
            raise ValueError(f"Different operations {op:04X} and {other:04X}")
        if 0x100 <= b < 0x120 or 0x500 <= a < 0x520:
            if not (0x100 <= b < 0x120 and a - b == 0x400):
                raise ValueError(f"Unmatched ROM operands {b:03X} and {a:03X}")
            pairs[b, a] += 1
    return pairs


def log_sites(words):
    """Map each candidate log PC to its first result slot in data RAM."""
    sites = {}
    for pc, word in enumerate(words):
        if word.operation not in (0x8200, 0x8201):
            continue
        variant = word.operation & 1
        unity = 0x108 if variant else 0x508
        # B100 inserts one idle slot after the two multiplies.
        end = pc - variant
        if end < 4 or pc + 3 >= len(words):
            raise ValueError(f"Truncated log sequence at PC {pc}")
        high, low, mul, mac = words[end - 4 : end]
        result = words[pc + 3]
        if not (
            high.operation == 0xE200 + variant
            and low.operation == 0xF200 + variant
            and high.data == low.data + 1
            and mul.operation == 0x2000 + variant
            and mac.operation == 0x3400 + variant
            and (mul.data, mac.data) == (low.data, high.data)
            and mul.operand == mac.operand == unity + 2
            and (not variant or words[end].operation == 1)
            and word.operand == unity
            and result.operation == 0xF600 + variant
        ):
            raise ValueError(f"Unexpected log sequence at PC {pc}")
        sites[pc] = result.data
    return sites


def compare(b_image, a_image):
    if __package__:
        from . import a100_dsp as a
        from . import b100_dsp as b
    else:
        import a100_dsp as a
        import b100_dsp as b

    if hashlib.sha256(a_image).hexdigest() != a.V44:
        raise ValueError("Expected the carved A100 V44 ATMEL controller image")
    sub, raw, _ = b.read_image(b_image)
    programs = {"B100": sub}
    pairs = Counter()
    frequencies = set()
    for pc in (451, 505):
        intervals = sub[pc + 15].operand - sub[pc + 34].operand - 2
        if intervals != ROM[sub[pc + 26].operand]:
            raise ValueError("Index scale inconsistent with gain table")

    for name, start in (("DSP20E", 449), ("DSP21E", 431)):
        words, params, values = a.load(a_image, name)
        programs[name] = words
        # P36 is the phase mask. P26 is the initial frequency control.
        period = params[36] + 1
        step = ROM[words[123].operand]
        if period != 2 * step:
            raise ValueError("Phase step inconsistent with oscillator mask")
        frequencies.add(b.fixed(params[26]) * step * b.FS / period)
        pairs.update(aligned_operands(sub[353:424], words[start : start + 71]))
        for pc, _, gains, _, _ in a.tables(words, params, values):
            if len(gains) == 33:
                # Mono, through gain interpolation. The A100 then smooths gain.
                pairs.update(aligned_operands(sub[451:492], words[pc - 11 : pc + 25]))
                if len(gains) - 1 != ROM[words[pc + 10].operand]:
                    raise ValueError(
                        "A100 band index scale inconsistent with gain table"
                    )
            elif len(gains) == 45:
                # Stereo front end differs. Compare only hold through indexing.
                pairs.update(aligned_operands(sub[463:478], words[pc - 3 : pc + 11]))
                # Scaling both samples by 1/16 loses eight power doublings.
                # PC 618 (DSP20E) adds an offset after the log to compensate.
                scale = ROM[words[pc - 37].operand]
                offset = ROM[words[pc - 9].operand]
                intervals = ROM[words[pc + 10].operand]
                lost = 2 * (24 - scale.bit_length())
                if offset * intervals != lost * (1 << 23):
                    raise ValueError("Stereo log offset inconsistent with input scale")
    # Factory loader at 0x2DD54. PC 0 starts at 0x2A608, 710 bytes total.
    offset = 0x2A608 - a.BASE
    programs["DSPTE"] = a.decode(a_image[offset : offset + 710])
    uses = {}
    for name, words in programs.items():
        base = 0x100 if name == "B100" else 0x500
        uses[name] = Counter(w.operand for w in words if base <= w.operand < base + 32)
    if set().union(*uses.values()) != ROM.keys():
        raise ValueError("Unexpected constant ROM coverage")

    if len(frequencies) != 1:
        raise ValueError("A100 oscillator frequencies disagree")
    logs = {name: log_sites(words) for name, words in programs.items()}
    return uses, pairs, frequencies.pop(), raw[0x58], logs


def report(b_image, a_image):
    uses, pairs, frequency, rate, logs = compare(b_image, a_image)
    print("Candidate 5.23 constants and static operand counts")
    print("B100 A100   raw word   value   B100  DSP20E  DSP21E  DSPTE  aligned")
    for slot in sorted({addr & 255 for addr in ROM}):
        b, a = 0x100 + slot, 0x500 + slot
        word = ROM.get(b, ROM.get(a))
        names = [f"{addr:03X}" if addr in ROM else "---" for addr in (b, a)]
        counts = [c[b] + c[a] for c in uses.values()]
        print(
            f"{names[0]}  {names[1]}  {word:9d}  2^{word.bit_length() - 24:<3d}"
            + "".join(f"{n:7d}" for n in counts)
            + f"{pairs[b, a]:9d}"
        )
    print(f"Beep initial frequency {frequency:.4f} Hz, B100 P58 raw {rate}")
    print("Log PC -> store PC and destination")
    for name, sites in logs.items():
        for pc, addr in sites.items():
            print(f"{name:6} {pc} -> {pc + 3} D{addr:03X}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--b100", type=Path, default=B100)
    parser.add_argument("--a100", type=Path, default=A100)
    args = parser.parse_args()
    try:
        report(args.b100.read_bytes(), args.a100.read_bytes())
    except (OSError, ValueError) as error:
        parser.error(str(error))
