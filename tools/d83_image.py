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


def command_switch(image: bytes, start: int) -> dict[int, int]:
    """Decode a chained DEC A / ADD A,#-n switch into {low six bits: target}.

    ``start`` is the code address of the first test after ``ANL A, #0x3F``.
    Each test is ``DEC A`` (one step) or ``ADD A, #n`` (256 - n steps),
    followed by ``JZ rel`` or ``JNZ +3; LJMP target``. The chain ends at
    the first instruction that is neither.
    """
    cases, value, pc = {}, 0, start
    while True:
        i = pc - LOAD
        if image[i] == 0x14:
            value, i = value + 1, i + 1
        elif image[i] == 0x24:
            value, i = value + 256 - image[i + 1], i + 2
        else:
            return cases
        if image[i] == 0x60:
            rel = image[i + 1] - 256 if image[i + 1] > 127 else image[i + 1]
            cases[value & 0x3F] = LOAD + i + 2 + rel
            pc = LOAD + i + 2
        elif image[i : i + 3] == b"\x70\x03\x02":
            cases[value & 0x3F] = image[i + 3] << 8 | image[i + 4]
            pc = LOAD + i + 5
        else:
            return cases


def command_switches(image: bytes):
    """Yield (address, cases) for each MOVX A,@DPTR; ANL A,#0x3F switch."""
    for match in re.finditer(rb"\xe0\x54\x3f(?=[\x14\x24])", image):
        cases = command_switch(image, LOAD + match.end())
        if len(cases) >= 4:
            yield LOAD + match.start(), cases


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
        for address, cases in command_switches(image):
            print(f"  Command switch at 0x{address:04X} (register byte -> handler)")
            for low, target in sorted(cases.items()):
                print(f"    0x{0xC0 | low:02X}  0x{target:04X}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path, help="A100_ATMEL_host.bin")
    args = parser.parse_args()
    try:
        report(args.image.read_bytes())
    except (OSError, ValueError) as error:
        parser.error(str(error))
