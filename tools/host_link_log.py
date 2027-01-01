"""Show the LS9's own log of its UART link to the controller (read-only).

``luci_service`` logs every frame it exchanges with the controller under the
Android log tag ``luciUART``. This tool opens a root shell on the speaker,
runs ``logcat`` for that tag and prints the frames in a compact form. It
writes nothing on the speaker. The default shell is telnet (NV ``telnet`` = 1,
settable from the speaker's web page). ``--ssh`` uses Dropbear instead, which
has to be started once per boot with ``start sshd`` from the telnet shell.

    python3 tools/host_link_log.py SPEAKER_IP            # buffered log
    python3 tools/host_link_log.py SPEAKER_IP --live 30  # follow for 30 s
    python3 tools/host_link_log.py SPEAKER_IP --ssh      # over SSH

The boot handshake only stays in the buffer for about a minute after a
restart. Wi-Fi credentials, SSIDs, IP and MAC addresses are masked unless
``--show-secrets`` is given.
"""

from __future__ import annotations

import argparse
import re
import socket
import subprocess
import sys
import time
from pathlib import Path

IAC, DONT, DO, WONT, WILL, SB, SE = 255, 254, 253, 252, 251, 250, 240
PATH = "export PATH=/system/bin:/system/xbin:/sbin:/bin"

# LUCI message names for the IDs seen on this link (luci_service build 3957).
NAMES = {
    5: "Version info",
    6: "Host version info",
    42: "RemoteUI",
    64: "volume control",
    90: "Device Name",
    91: "Device Mac ID",
    103: "ddms status",
    105: "ddms ssid",
    106: "speaker type",
    111: "Tunnel Start",
    112: "Tunnel Data",
    114: "RebootRequest",
    115: "OnReboot",
    124: "netstatus",
    151: "RSSI",
    208: "NV Read",
    223: "FirmUpg_reb_internet",
    253: "DeviceBandwidth",
    43689: "UART_READY_CHK",
    43690: "UART_READY",
}

_SECRETS = (
    (re.compile(r"(passphrase:|ssid:|SSID:)\S*"), r"\1<masked>"),
    (re.compile(r"\b[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}\b"), "<mac>"),
    (re.compile(r"\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b"), "<ip>"),
    (re.compile(r"(ddms status.*?,\w+,)\S+|(ddms ssid\s+)\S+"), r"\1\2<masked>"),
)
_READ = re.compile(
    r"read\(\) RemoteID = (\d+) Command = (\d+) Type = (\d+) Status = (\d+) "
    r"DataLen = (\d+)(?: sData = (.*))?$"
)
_WRITE = re.compile(r"write\(\) MID = (\d+)\s+bytes = (\d+) data = (.*?) m_fd")


def telnet(host: str, command: str, idle: float, limit: float) -> str:
    """Run one shell command over telnet, refusing every option."""
    sock = socket.create_connection((host, 23), timeout=10)
    sock.settimeout(0.5)
    out, sent, start = bytearray(), False, time.time()
    last = start
    while time.time() - last < idle and time.time() - start < limit:
        try:
            data = sock.recv(65536)
        except TimeoutError:
            if not sent and time.time() - start > 1.5:
                sock.sendall(command.encode() + b"\r\nexit\r\n")
                sent, last = True, time.time()
            continue
        if not data:
            break
        last = time.time()
        i, reply = 0, bytearray()
        while i < len(data):
            if (
                data[i] == IAC
                and i + 2 < len(data)
                and data[i + 1] in (DO, DONT, WILL, WONT)
            ):
                refuse = WONT if data[i + 1] in (DO, DONT) else DONT
                reply += bytes([IAC, refuse, data[i + 2]])
                i += 3
            elif data[i] == IAC and i + 1 < len(data) and data[i + 1] == SB:
                end = data.find(bytes([IAC, SE]), i)
                i = len(data) if end < 0 else end + 2
            elif data[i] == IAC:
                i += 2
            else:
                out.append(data[i])
                i += 1
        if reply:
            sock.sendall(reply)
    sock.close()
    return out.decode("utf-8", "replace").replace("\r", "")


# Dropbear on build 3957 offers only an ssh-rsa host key and SHA-1 algorithms.
# The host key is pinned in fw/known_hosts, as for the other LS9 tools.
_KNOWN_HOSTS = Path(__file__).resolve().parents[1] / "fw" / "known_hosts"
SSH_OPTIONS = (
    "-o", "BatchMode=yes",
    "-o", "ConnectTimeout=8",
    "-o", "HostKeyAlgorithms=+ssh-rsa",
    "-o", "PubkeyAcceptedAlgorithms=+ssh-rsa",
    "-o", "KexAlgorithms=+diffie-hellman-group14-sha1,diffie-hellman-group1-sha1",
    "-o", "Ciphers=+aes128-cbc,3des-cbc",
    "-o", "MACs=+hmac-sha1",
    "-o", "StrictHostKeyChecking=yes",
    "-o", f"UserKnownHostsFile={_KNOWN_HOSTS}",
)  # fmt: skip


def ssh(host: str, command: str, limit: float) -> str:
    result = subprocess.run(
        ["ssh", *SSH_OPTIONS, f"root@{host}", command],
        capture_output=True,
        text=True,
        errors="replace",
        timeout=limit,
        check=False,
    )
    if result.returncode not in (0, 143):
        raise SystemExit(f"ssh failed: {result.stderr.strip()[-200:]}")
    return result.stdout


def describe(line: str) -> str | None:
    stamp = line[:18]
    if match := _READ.search(line):
        _remote, mid, ctype, status, length, data = match.groups()
        if data is None and length != "0":
            return None  # the same frame is logged again with its payload
        name = NAMES.get(int(mid), f"0x{int(mid):04x}")
        text = f" {data!r}" if data else ""
        err = f" status {status}" if status != "0" else ""
        return f"{stamp} ctrl→LS9  {name:<20} type {ctype} len {length}{err}{text}"
    if match := _WRITE.search(line):
        mid, size, data = match.groups()
        name = NAMES.get(int(mid), f"0x{int(mid):04x}")
        text = "" if data in ("", "(null)") else f" {data[:80]!r}"
        return f"{stamp} LS9→ctrl  {name:<20} {int(size) - 10:4d} B{text}"
    return None


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("host")
    ap.add_argument("--live", type=int, metavar="SECONDS", help="follow the log")
    ap.add_argument("--raw", action="store_true", help="print logcat lines as-is")
    ap.add_argument("--show-secrets", action="store_true")
    ap.add_argument("--ssh", action="store_true", help="use SSH instead of telnet")
    args = ap.parse_args()

    if args.live:
        cmd = f"{PATH}; logcat -v time -s luciUART:V & sleep {args.live}; kill $!"
        if args.ssh:
            text = ssh(args.host, cmd, limit=args.live + 30)
        else:
            text = telnet(args.host, cmd, idle=args.live + 5, limit=args.live + 30)
    else:
        cmd = f"{PATH}; logcat -d -v time -s luciUART:V"
        text = ssh(args.host, cmd, 120) if args.ssh else telnet(args.host, cmd, 8, 120)

    for line in text.splitlines():
        if "luciUART" not in line:
            continue
        shown = line if args.raw else describe(line)
        if shown is None:
            continue
        if not args.show_secrets:
            for pattern, repl in _SECRETS:
                shown = pattern.sub(repl, shown)
        print(shown)
    return 0


if __name__ == "__main__":
    sys.exit(main())
