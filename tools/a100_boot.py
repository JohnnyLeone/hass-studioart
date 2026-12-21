"""Trace A100 V44 startup and power calls in the two private host images."""

import argparse
import struct
from pathlib import Path

if __package__:
    from .a100_timers import BASE, HOST, ST_BASE, compare
else:
    from a100_timers import BASE, HOST, ST_BASE, compare


def branches(image, base, start, end):
    """Decode local Thumb BL instructions. Within 4 MiB both J bits are set."""
    for pc in range(start, end - 3, 2):
        i = pc - base
        hi, lo = struct.unpack_from("<HH", image, i)
        if hi & 0xF800 != 0xF000 or lo & 0xF800 != 0xF800:
            continue
        delta = ((hi & 0x3FF) << 12) | ((lo & 0x7FF) << 1)
        if hi & 0x400:
            delta -= 1 << 22
        yield pc, pc + 4 + delta


def calls(image, base, target, start, end):
    """Find BL calls and simple constant arguments in R0.

    Only recognize the adjacent MOVS, optionally followed by LSLS, ADDS
    or a byte store. No propagation across branches or other calls.
    """
    for pc, destination in branches(image, base, start, end):
        if destination != target:
            continue
        i = pc - base
        prev = struct.unpack_from("<H", image, i - 2)[0] if i >= 2 else 0xFFFF
        arg = None
        if prev & 0xFF00 == 0x2000:
            arg = prev & 255
        elif i >= 4 and image[i - 3] == 0x20:
            value = image[i - 4]
            if prev & 0xF83F == 0:  # lsls r0, r0, #n
                arg = (value << (prev >> 6)) & 0xFFFFFFFF
            elif prev & 0xFF00 == 0x3000:
                arg = value + (prev & 255)
            elif prev & 0xF807 == 0x7000:  # strb r0, [Rn, #imm]
                arg = value
        yield pc, arg


def switch_targets(image, base, switch):
    """Resolve the STM32 halfword offsets and single B stubs for cases 4 and 5."""
    offset = switch - base
    for i in range(image[offset]):
        pc = switch + 2 * image[offset + 1 + i]
        opcode = struct.unpack_from("<H", image, pc - base)[0]
        if opcode & 0xF800 == 0xE000:
            pc += 4 + 2 * ((opcode & 0x3FF) - (opcode & 0x400))
        yield pc


def trace(atmel, stm32):
    """Validate both builds and decode their independent dispatch tables."""
    compare(atmel, stm32)  # checks both V44 hashes and timer definitions
    arm_cases = struct.unpack_from("<6I", atmel, 0x2FFAC - BASE)
    st_cases = tuple(switch_targets(stm32, ST_BASE, 0x0800CBCC))

    def read(image, base, init, cases, dispatch, delay, jobs, arm):
        def args(target, start, end):
            return tuple(value for _, value in calls(image, base, target, start, end))

        return {
            "vectors": struct.unpack_from("<II", image),
            "init": tuple(dest for _, dest in branches(image, base, *init)),
            "cases": cases,
            "callers": tuple(calls(image, base, dispatch, base, base + len(image))),
            "close_ms": args(delay, cases[0], cases[1]),
            "open_ms": args(delay, cases[1], cases[2]),
            "standby_ms": args(delay, cases[4], cases[5]),
            "jobs": args(*jobs),
            "timers": args(*arm),
        }

    return {
        "Atmel": read(
            atmel,
            BASE,
            (0x3BCDC, 0x3BD00),
            arm_cases,
            0x2EE7C,
            0x3D178,
            (0x28460, 0x23DB4, 0x23DD2),
            (0x3A598, 0x36C12, 0x36C30),
        ),
        "STM32": read(
            stm32,
            ST_BASE,
            (0x0801805A, 0x08018080),
            st_cases,
            0x0800CBB8,
            0x080178B0,
            (0x0800FF64, 0x0800F260, 0x0800F27E),
            (0x08006894, 0x0800FCC6, 0x0800FCE4),
        ),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--atmel", type=Path, default=HOST / "A100_ATMEL_host.bin")
    parser.add_argument("--stm32", type=Path, default=HOST / "A100_ST32_host.bin")
    args = parser.parse_args()
    try:
        builds = trace(args.atmel.read_bytes(), args.stm32.read_bytes())
    except (OSError, ValueError) as error:
        raise SystemExit(str(error)) from error
    for name, result in builds.items():
        sp, reset = result["vectors"]
        print(f"{name} V44   SP {sp:#010x}   reset {reset:#010x}")
        print("  board init", " ".join(map(hex, result["init"])))
        for action, addr in enumerate(result["cases"]):
            sites = [hex(pc) for pc, arg in result["callers"] if arg == action]
            locations = ", ".join(sites) or "—"
            print(f"  action {action} at {addr:#010x}   called from {locations}")
        for pc, arg in result["callers"]:
            if arg is None:
                print(f"  unresolved argument at {pc:#010x}")
        for field in ("close_ms", "open_ms", "standby_ms", "jobs", "timers"):
            print(f"  {field:12} {result[field]}")
