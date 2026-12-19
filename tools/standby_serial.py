"""Listen to A100 service USB on macOS/Linux (Python 3.12+). No serial writes."""

import argparse
import os
import re
import select
import termios
import time
import tty


def describe(line: bytes) -> str | None:
    """Only print command IDs and the numeric timer fields, never raw logs."""
    if match := re.fullmatch(rb"ID:([0-9a-fA-F]{4})", line):
        code = int(match[1], 16)
        return f"G{code >> 8} 0x{code & 255:02X}"
    if match := re.fullmatch(
        rb'\{"timersty":1,"delay":(\d{1,5}),"remain":(\d{1,5})\}(?: \d+)?', line
    ):
        return f"Standby {int(match[1])} min, {int(match[2])} left"
    if re.fullmatch(rb'\{"timersty":0\}(?: \d+)?', line):
        return "Standby timer off"
    return None


def listen(port: str, seconds: int) -> None:
    fd = os.open(port, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
    with os.fdopen(fd, "rb", buffering=0) as stream:
        original = termios.tcgetattr(fd)
        settings = termios.tcgetattr(fd)
        tty.cfmakeraw(settings)
        settings[2] |= termios.CLOCAL | termios.CREAD
        settings[4] = settings[5] = termios.B115200
        try:
            termios.tcsetattr(fd, termios.TCSANOW, settings)
            start = time.monotonic()
            pending = b""
            while (left := seconds - (time.monotonic() - start)) > 0:
                if not select.select([fd], [], [], left)[0]:
                    break
                if not (data := stream.read(4096)):
                    break
                *lines, pending = (pending + data).split(b"\n")
                pending = pending[-4096:]
                for line in lines:
                    if message := describe(line.strip()):
                        print(
                            f"{time.monotonic() - start:7.2f}s  {message}", flush=True
                        )
        finally:
            termios.tcsetattr(fd, termios.TCSANOW, original)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", help="A100 serial device, e.g. /dev/cu.usbserial-…")
    parser.add_argument("--seconds", type=int, default=30)
    args = parser.parse_args()
    listen(args.port, args.seconds)
