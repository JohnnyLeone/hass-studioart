"""Compare scheduler settings and callback addresses in both A100 V44 images offline."""

import argparse
import hashlib
import struct
from pathlib import Path

if __package__:
    from .a100_dsp import BASE, V44
else:
    from a100_dsp import BASE, V44

HOST = Path(__file__).resolve().parents[1] / "fw/host-images"
ST_BASE = 0x08005000
ST_V44 = "7c38cfaa37ece907baf85ef2cef3ce9ccd5db03eff0de7cd33bd8042b57d7ba9"
RECORD = struct.Struct("<BBxxI")


def expand(data: bytes, size: int) -> bytes:
    """Reproduce STM32 V44's initialized RAM copy at 0x080062E4."""
    src = iter(data)
    ram = bytearray()
    try:
        while len(ram) < size:
            tag = next(src)
            literals = (tag & 7) or next(src)
            count = (tag >> 4) or next(src)
            if not literals:
                raise ValueError("Invalid literal count")
            for _ in range(literals - 1):
                ram.append(next(src))
            if tag & 8:
                distance = next(src)
                if not 0 < distance <= len(ram):
                    raise ValueError("Invalid copy distance")
                # The source and destination may overlap.
                for _ in range(count + 2):
                    ram.append(ram[-distance])
            else:
                ram.extend(bytes(count))
    except StopIteration as exc:
        raise ValueError("Truncated STM32 initializer") from exc
    if len(ram) != size:
        raise ValueError("STM32 initializer exceeds RAM block")
    return bytes(ram)


def compare(atmel: bytes, stm32: bytes):
    """Return matching timer records with the two dispatch targets."""
    if hashlib.sha256(atmel).hexdigest() != V44:
        raise ValueError("Expected A100 Atmel V44 controller image")
    if hashlib.sha256(stm32).hexdigest() != ST_V44:
        raise ValueError("Expected A100 STM32 V44 controller image")

    # Atmel startup copies the data immediately following its record.
    offset = 0x27F9C - BASE
    _, length, _ = struct.unpack_from("<III", atmel, offset)
    table = atmel[offset + 12 : offset + 12 + length]
    # STM32 startup uses a source pointer and a compressed RAM block.
    source, dest, size, _ = struct.unpack_from("<4I", stm32, 0x0803895C - ST_BASE)
    ram = expand(stm32[source - ST_BASE :], size)
    start = 0x20000128 - dest
    if table != ram[start : start + length]:
        raise ValueError("Controller timer tables differ")

    # Atmel dispatches via absolute addresses. The STM32 switch helper
    # at 0x0801640E reads a case count, then offsets in halfwords.
    switch = 0x08006640
    cases = switch - ST_BASE
    rows = []
    for timer, repeat, ms in RECORD.iter_unpack(table):
        target = struct.unpack_from("<I", atmel, 0x3594C - BASE + 4 * timer)[0]
        index = min(timer, stm32[cases])
        other = switch + 2 * stm32[cases + 1 + index]
        rows.append((timer, repeat, ms, target, other))
    return sorted(rows)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--atmel", type=Path, default=HOST / "A100_ATMEL_host.bin")
    parser.add_argument("--stm32", type=Path, default=HOST / "A100_ST32_host.bin")
    args = parser.parse_args()
    try:
        rows = compare(args.atmel.read_bytes(), args.stm32.read_bytes())
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(f"{len(rows)} identical timer records in both V44 controllers")
    print("ID  Delay ms   Firings    Atmel     STM32")
    for timer, repeat, ms, target, other in rows:
        firings = "periodic" if repeat == 255 else str(repeat or 1)
        print(f"{timer:2}  {ms:8}  {firings:>8}  0x{target:05X}  0x{other:08X}")
