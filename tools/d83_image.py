"""Split the DARR83 radio update inside an A100 V44 host image, offline.

Prints the bootloader, MU and CU layout, their version strings and, for each
log string, the code that loads its address. Standard library only. Never
contacts a speaker and never prints link identifiers or serial numbers.
See docs/D83_RADIO.md.
"""

import argparse
import hashlib
import re
from pathlib import Path

V44 = "21ed2460b3a6e0258c3a24fc7980bb83f867990a52a4449470bb93ee1aa51803"
UPDATE = 0x26C  # file offset of the radio update in A100_ATMEL_host.bin
UPDATE_SIZE = 100_272
LOAD = 0x2000  # 8051 code address of each application image
IMAGES = {"MU": (0x3100, 0x10100), "CU": (0x10100, UPDATE_SIZE)}
# MOV R0..R7, #imm opcodes plus MOV A, #imm, used for the split address loads
IMMEDIATE = {0x74, *range(0x78, 0x80)}


def split(host: bytes) -> dict[str, bytes]:
    """Return the bootloader and the two application images."""
    if hashlib.sha256(host).hexdigest() != V44:
        raise ValueError("Expected the carved 243,028-byte A100 V44 controller image")
    update = host[UPDATE : UPDATE + UPDATE_SIZE]
    parts = {"boot": update[: IMAGES["MU"][0]]}
    for name, (start, end) in IMAGES.items():
        parts[name] = update[start:end]
    return parts


def strings(image: bytes, minimum: int = 3):
    """Yield (code address, text) for NUL-terminated printable strings."""
    for match in re.finditer(rb"[ -~][ -~\r\n]{%d,}\x00" % (minimum - 1), image):
        yield LOAD + match.start(), match.group()[:-1].decode().strip()


def loads(image: bytes, address: int, window: int = 12) -> list[int]:
    """Find code that loads both address bytes as immediates close together.

    The compiler passes a string to its print routine as low byte in one
    register and high byte in another (for example R2 and R3).
    """
    lo, hi = address & 0xFF, address >> 8
    found = []
    for i in range(1, len(image) - 1):
        if image[i] != lo or image[i - 1] not in IMMEDIATE:
            continue
        segment = image[max(0, i - window) : i + window]
        if any(
            segment[j] in IMMEDIATE and segment[j + 1] == hi
            for j in range(len(segment) - 1)
        ):
            found.append(LOAD + i - 1)
    return found


def report(host: bytes) -> None:
    parts = split(host)
    print(
        f"Bootloader {len(parts['boot'])} bytes: {parts['boot'][0x15F:0x184].decode()}"
    )
    for name in IMAGES:
        image = parts[name]
        entry = image[1] << 8 | image[2] if image[0] == 0x02 else None
        version = next(t for _, t in strings(image) if t.startswith("Revox WA"))
        where = f"code 0x{LOAD:04X}, reset LJMP 0x{entry:04X}"
        print(f"\n{name}: {len(image)} bytes at {where}")
        print(f"  {version}")
        for address, text in strings(image, 4):
            refs = loads(image, address)
            if refs and not re.search(r"[0-9A-F]{6,}", text):
                where = ", ".join(f"0x{r:04X}" for r in refs[:4])
                print(f"  0x{address:04X}  {text[:44]:44}  {where}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path, help="A100_ATMEL_host.bin")
    args = parser.parse_args()
    try:
        report(args.image.read_bytes())
    except (OSError, ValueError) as error:
        parser.error(str(error))
