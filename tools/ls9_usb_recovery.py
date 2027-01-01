"""macOS A100 USB inventory, passive enumeration watch and V44 checks.

Only --check needs the internal LS9 UART service and temporary log mirror.
Inventory and --watch never open a port. No NV writes, boots or image transfers.
"""

import argparse
import binascii
import fcntl
import os
import plistlib
import re
import select
import subprocess
import termios
import time
import tty
from pathlib import Path

from . import ls9_bt_rollback as bt
from . import ls9_control_check as control

VERSION = b"libre get 208 READ_FwVersion"
FTDI = (0x0403, 0x6001)
MARVELL = (0x1286, 0x8174)  # Comparison device only. Unconfirmed on A100.
LINUX_PID = 0x0D02  # p3957 init.rc. No vendor ID specified there.
QUERIES = {key: b"libre get 208 READ_" + key for key in bt.FIELDS}


def inventory(devices):
    """Match the actual callout child. Never guess from a serial path."""
    ports = set()
    candidate = False

    def visit(node, a100=False):
        nonlocal candidate
        if node.get("IOObjectClass") == "IOUSBHostDevice":
            ids = node.get("idVendor"), node.get("idProduct")
            a100 = ids == FTDI and node.get("USB Product Name") == "REVOXA100"
            candidate |= ids == MARVELL
        port = node.get("IOCalloutDevice", "")
        if a100 and re.fullmatch(r"/dev/cu\.usbserial-[\w-]+", port):
            ports.add(port)
        for child in node.get("IORegistryEntryChildren", []):
            visit(child, a100)

    for node in devices:
        visit(node)
    return ports, candidate


def registry():
    usb = subprocess.check_output(
        ["ioreg", "-a", "-r", "-c", "IOUSBHostDevice", "-l"], timeout=10
    )
    if not usb.strip():
        raise ValueError("no USB device inventory returned by macOS")
    return plistlib.loads(usb)


def attachments(devices):
    """Keep registry IDs in memory. Attribute interfaces to their own device."""
    found = {}

    def visit(node, owner=None):
        kind = node.get("IOObjectClass")
        if kind == "IOUSBHostDevice":
            owner = node.get("IORegistryEntryID")
            ids = node.get("idVendor"), node.get("idProduct")
            if owner is not None and None not in ids:
                found.setdefault(owner, (ids, set()))
            else:
                owner = None
        if kind == "IOUSBHostInterface" and owner is not None:
            subclass = node.get("bInterfaceSubClass")
            if subclass is not None:
                found[owner][1].add(subclass)
        for child in node.get("IORegistryEntryChildren", []):
            visit(child, owner)

    for device in devices:
        visit(device)
    return found


def watch(seconds):
    """Poll macOS only. Never open a serial device or send a USB transfer."""
    start = time.monotonic()
    previous = None
    seen = False
    samples = 0
    while True:
        devices = registry()
        current = attachments(devices)
        samples += 1
        elapsed = time.monotonic() - start
        baseline = previous is None
        if baseline:
            print(f"Baseline A100 ports: {len(inventory(devices)[0])}", flush=True)
            previous = {}
        for key in sorted(previous.keys() | current.keys()):
            if previous.get(key) == current.get(key):
                continue
            ids, subclasses = current.get(key) or previous[key]
            if baseline and ids not in (MARVELL, FTDI) and ids[1] != LINUX_PID:
                continue
            event = "baseline" if baseline else "attached"
            if key not in current:
                event = "removed"
            elif key in previous:
                event = "updated"
            label = f"{ids[0]:04x}:{ids[1]:04x}"
            if ids == MARVELL:
                seen = True
                label += " candidate only"
            elif ids[1] == LINUX_PID:
                label += " matches Linux PID only"
            types = ",".join(f"{n:02x}" for n in sorted(subclasses)) or "unknown"
            print(f"{elapsed:6.2f}s {event} {label} subclass={types}", flush=True)
        previous = current
        if elapsed >= seconds:
            break
        time.sleep(min(0.25, seconds - elapsed))
    print(f"{samples} snapshots. Observed 1286:8174: {seen}. Boot mode unverified.")


def value(data, key):
    """Ignore console text, command echoes and other UART traffic."""
    replies = []
    for match in re.finditer(rb"\xaa\xaa.\x00\xd0", data, re.DOTALL):
        at = match.start()
        header = data[at : at + 10]
        size = int.from_bytes(header[8:], "big")
        crc = int.from_bytes(header[6:8], "big")
        body = data[at + 10 : at + 10 + size]
        if (
            len(header) != 10
            or header[2] != 2
            or header[5] != 0
            or len(body) != size
            or not crc
            or crc != binascii.crc_hqx(header[:6] + header[8:] + body, 0)
        ):
            raise ValueError("invalid UART setting reply")
        field, sep, payload = body.partition(b":")
        if not sep or field != key or not payload:
            raise ValueError("unexpected UART setting reply")
        replies.append(payload)
    if len(replies) != 1:
        raise ValueError("expected one fresh UART reply")
    return replies[0]


def controller(query):
    """Local V44 only. Never print the identifying fields in getvalue."""
    before = query(b"help")
    if not all(token in before for token in (b"help", b"libre", b"getvalue")):
        raise ValueError("service shell unavailable")
    status = query(b"getvalue")
    if not re.search(rb"(?m)^MCU version +:V44\r?$", status):
        raise ValueError("expected A100 controller V44")
    if b"\xaa\xaa" in before + status or b"Ls9 drv" in before + status:
        raise ValueError("diagnostic logging already active")


def check(query, name, path):
    controller(query)
    if path is None:
        return None
    before = query(VERSION)
    if VERSION not in before or b"\xaa\xaa" in before or b"Ls9 drv" in before:
        raise ValueError("missing echo or diagnostic logging already active")
    try:
        query(b"libre openlog")
        results = []
        for _ in range(2):
            settings = {key: value(query(cmd), key) for key, cmd in QUERIES.items()}
            results.append(bt.snapshot(settings, name))
        if results[0] != results[1]:
            raise ValueError("inconsistent USB reads")
        return bt.compare(results[0], path)
    finally:
        # Raised from here, this replaces any earlier error; the text says so.
        query(b"libre closelog")
        after = query(VERSION)
        if VERSION not in after or b"\xaa\xaa" in after or b"Ls9 drv" in after:
            raise ValueError(
                "could not confirm normal logging after check; "
                "power-cycle the A100 to clear the controller's log mirror"
            )


def run(port, name, path):
    # TIOCEXCL blocks new readers but doesn't disconnect existing ones.
    busy = subprocess.run(
        ["lsof", port, port.replace("/cu.", "/tty.")],
        capture_output=True,
        timeout=5,
    )
    if busy.returncode != 1 or busy.stdout or busy.stderr:
        raise ValueError("close other serial readers before checking")
    with open(
        port,
        "r+b",
        buffering=0,
        opener=lambda p, f: os.open(p, f | os.O_NOCTTY | os.O_NONBLOCK),
    ) as stream:
        fd = stream.fileno()
        fcntl.ioctl(fd, termios.TIOCEXCL)
        original = termios.tcgetattr(fd)
        raw = termios.tcgetattr(fd)
        tty.cfmakeraw(raw)
        raw[2] |= termios.CLOCAL | termios.CREAD
        raw[4] = raw[5] = termios.B115200

        def query(cmd):
            packet = cmd + b"\r\n"
            if os.write(fd, packet) != len(packet):
                raise OSError("incomplete USB command")
            deadline = time.monotonic() + 0.75
            data = bytearray()
            while (left := deadline - time.monotonic()) > 0:
                if not select.select([fd], [], [], left)[0]:
                    break
                chunk = os.read(fd, 4096)
                if not chunk:
                    raise OSError("USB disconnected")
                data.extend(chunk)
            return bytes(data)

        try:
            termios.tcsetattr(fd, termios.TCSANOW, raw)
            return check(query, name, path)
        finally:
            termios.tcsetattr(fd, termios.TCSANOW, original)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group()
    group.add_argument(
        "--controller", action="store_true", help="check V44 without any LS9 request"
    )
    group.add_argument(
        "--check", type=Path, help="verify against a local stock baseline"
    )
    group.add_argument(
        "--watch", type=int, metavar="SECONDS", help="observe USB enumeration only"
    )
    parser.add_argument("--name", help="expected A100 name for --check")
    args = parser.parse_args()
    if bool(args.check) != bool(args.name):
        parser.error("supply both --check and --name, or neither")
    try:
        if args.watch is not None:
            if args.watch < 1:
                parser.error("--watch needs a positive duration")
            return watch(args.watch)
        ports, candidate = inventory(registry())
        print(f"A100 ports: {len(ports)}. Marvell 1286:8174 candidate: {candidate}.")
        if not args.check and not args.controller:
            return
        if len(ports) != 1 or candidate:
            raise ValueError("need exactly one A100 in normal service mode")
        if args.check and not args.check.is_file():
            raise ValueError("missing stock baseline")
        mode = run(ports.pop(), args.name, args.check)
    except (
        OSError,
        ValueError,
        termios.error,
        subprocess.SubprocessError,
        plistlib.InvalidFileException,
    ) as error:
        parser.exit(1, f"STOP. {control.describe(error)}\n")
    if mode is None:
        print("A100 V44 controller responds. LS9 status unknown.")
        return
    print(f"USB verified p3957 identity and BT_CONTROLLER={mode} twice. Mirror off.")
    if mode == "0":
        parser.exit(10, "Restore target is 3. Stop for approval and recovery checks.\n")


if __name__ == "__main__":
    main()
