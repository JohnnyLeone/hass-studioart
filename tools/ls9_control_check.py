"""Read-only LS9 control and boot checks over SSH using fw/known_hosts.

Run python3 -m tools.ls9_control_check SPEAKER_IP --samples 91 --interval 10.
The boot ID stays in memory. An outage, service replacement or reboot fails
the run even if a later sample succeeds.
"""

import argparse
import hashlib
import os
import re
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path
from uuid import UUID

from . import host_link_log, revox_cli

# Keep the boot record even if luci_service has disappeared. Only transport
# counters, boot ID and local socket inode, never raw logs or addresses.
_STATUS = r"""p=$(pidof MessageBoxHandler)
read up rest </proc/uptime
read boot </proc/sys/kernel/random/boot_id
test -n "$p" || exit 1
start=$(busybox cut -d " " -f 22 /proc/$p/stat)
hci=$(busybox awk '$0=="hci_single_chan" {n++}
    END {if(NR) print n+0}' /proc/$p/task/*/comm) || exit 1
echo CONTROL $boot $up $p $start $hci
l=$(pidof luci_service)
if test -n "$l"; then
    stats=$(busybox awk '/^VmRSS:/ {rss=$2} /^Threads:/ {n=$2}
        END {print rss,n}' /proc/$l/status)
    fds=$(busybox ls /proc/$l/fd | busybox wc -l)
    ticks=$(busybox cut -d " " -f 22 /proc/$l/stat)
    busybox awk '/^VmHWM:/ {print "PEAK",$2}' /proc/$l/status
    busybox awk '{print "CPU",$14+$15}' /proc/$l/stat
    busybox awk '/^Anonymous:/ {s+=$2; seen=1} END{if(seen) print "ANON",s}' \
        /proc/$l/smaps 2>/dev/null
    busybox awk -v leader="$l" '
        $2=="(UARTLUCIControl)" {uart+=$14+$15}
        $2=="(LucicontrolServ)" {dispatch+=$14+$15}
        $2 ~ /^\(Binder_/ {binder+=$14+$15}
        $2 ~ /^\(LuciClient/ || $2=="(LUCIUDPControll)" {net+=$14+$15}
        $2=="(luci_service)" && $1!=leader {unnamed+=$14+$15}
        END {if(NR) {
            print "WORKERS",uart+0,dispatch+0,binder+0,net+0
            print "UNNAMED",unnamed+0
        }}' \
        /proc/$l/task/*/stat 2>/dev/null
else
    l=0; stats="0 0"; fds=0; ticks=0
fi
free=$(busybox awk '/^MemFree:/ {print $2}' /proc/meminfo)
oom=$(busybox dmesg | busybox grep -c 'Killed process .* (luci_service)')
echo LUCI $l $ticks $stats $fds $free $oom
busybox awk '/\.ble_sys_ctrl$/ && $6=="03" {n++; inode=$7}
    END {if(NR) print "BLE",n+0; if(n==1) print "BLE_INODE",inode}' \
    /proc/net/unix 2>/dev/null
busybox awk '$1=="0:" {for(i=2;i<=NF;i++) if ($i ~ /^(tx|rx):/) print "UART",$i}' \
    /proc/tty/driver/serial 2>/dev/null
busybox awk '$2 ~ /:1E61$/ && $4=="01" {print "TCP",$5}
    $4=="0A" {if ($2 ~ /:1E61$/) a++; if ($2 ~ /:C357$/) b++}
    END {print "LISTEN",a+0,b+0}' /proc/net/tcp /proc/net/tcp6
"""


@dataclass(frozen=True)
class Session:
    boot: UUID = field(repr=False)
    uptime: float
    pid: int
    start: int
    hci_threads: int

    def change(self, previous):
        if self.boot != previous.boot or self.uptime < previous.uptime:
            return "reboot"
        if (self.pid, self.start) != (previous.pid, previous.start):
            return "service replaced"
        return "same session"


def parse_session(text):
    matches = re.findall(
        r"(?:^|>)CONTROL ([0-9a-fA-F-]{36}) (\d+\.\d+) (\d+) (\d+) (\d+)$",
        text,
        re.MULTILINE,
    )
    if len(matches) != 1:
        raise ValueError("missing or ambiguous service status")
    boot, up, pid, start, threads = matches[0]
    if not UUID(boot).int or not int(pid) or not int(start):
        raise ValueError("invalid boot or handler identity")
    return Session(UUID(boot), float(up), int(pid), int(start), int(threads))


class MissingVolumeReply(ValueError):
    """The subscription succeeded but this socket got no valid volume reply."""


def luci_volume(host):
    with revox_cli.event_connect(host) as peer:
        # Wait for the subscription acknowledgement. Back-to-back requests
        # can lose the volume reply. Ignore pushes and error frames.
        expect = 0x03
        for _ in range(16):
            try:
                frame = revox_cli.read_event_frame(peer)
            except TimeoutError as exc:
                if expect == 0x40:
                    raise MissingVolumeReply from exc
                raise
            if frame is None:
                break
            op, status, payload = frame
            if op != expect or status != 1:
                continue
            if op == 0x03:
                expect = 0x40
                peer.sendall(revox_cli.build_event_frame(expect, version=1))
            elif re.fullmatch(rb"[0-9]{1,3}", payload) and int(payload) <= 100:
                return int(payload)
    if expect == 0x40:
        raise MissingVolumeReply
    raise ValueError("no subscription acknowledgement")


def playback(host):
    group, query, reply = revox_cli.READS["playback"]
    data = revox_cli.request(host, group, query, reply)
    if not isinstance(data, dict) or not all(
        type(data.get(k)) is int for k in ("source", "state", "volume")
    ):
        raise ValueError("no playback reply")
    return f"source={data['source']} state={data['state']} volume={data['volume']}"


# Fixed texts these tools raise as OSError without an errno.
_FIXED_ERRORS = ("LUCI deadline expired", "incomplete USB command", "USB disconnected")


def describe(error):
    """A fixed text for an error, without host names, addresses or paths.

    Subprocess errors repeat the whole SSH command line (with the speaker's
    address) and OSError the device path (a USB adapter's serial number).
    """
    command = getattr(error, "cmd", None)
    tool = "SSH"
    if isinstance(command, list) and command[:1] in (["ioreg"], ["lsof"]):
        tool = command[0]
    if isinstance(error, subprocess.TimeoutExpired):
        return f"{tool} command timed out"
    if isinstance(error, subprocess.CalledProcessError):
        return f"{tool} command failed (exit {error.returncode})"
    if isinstance(error, subprocess.SubprocessError):
        return "SSH command failed"
    if isinstance(error, OSError):
        if error.args and error.args[0] in _FIXED_ERRORS:
            return error.args[0]
        return error.strerror or type(error).__name__
    return str(error)


def ssh_status(host):
    known_hosts = Path(__file__).resolve().parents[1] / "fw" / "known_hosts"
    return subprocess.run(
        [
            "ssh",
            "-T",
            "-oBatchMode=yes",
            "-oConnectTimeout=5",
            "-oHostKeyAlgorithms=+ssh-rsa",
            "-oStrictHostKeyChecking=yes",
            f"-oUserKnownHostsFile={known_hosts}",
            f"root@{host}",
            f"{host_link_log.PATH}; {_STATUS}",
        ],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=10,
        check=True,
    ).stdout


def activity(status):
    """Keep process and UART totals separate from live TCP queue sizes."""
    for tag, label in (
        ("PEAK", "peak_kib"),
        ("ANON", "anon_kib"),
        ("CPU", "cpu_ticks"),
        ("UNNAMED", "unnamed_ticks"),
        ("BLE", "ble_control_connected"),
    ):
        if match := re.search(rf"^{tag} (\d+)$", status, re.MULTILINE):
            yield f"{label}={match[1]}"
    workers = re.search(r"^WORKERS (\d+) (\d+) (\d+) (\d+)$", status, re.MULTILINE)
    if workers:
        names = ("uart", "dispatch", "binder", "net")
        for name, ticks in zip(names, workers.groups(), strict=True):
            yield f"{name}_ticks={ticks}"
    for direction, count in re.findall(r"^UART (rx|tx):(\d+)$", status, re.MULTILINE):
        yield f"uart_{direction}={count}"
    queues = re.findall(r"^TCP ([0-9A-Fa-f]+):([0-9A-Fa-f]+)$", status, re.MULTILINE)
    yield f"tcp_clients={len(queues)}"
    yield f"tcp_tx_bytes={sum(int(tx, 16) for tx, _ in queues)}"
    yield f"tcp_rx_bytes={sum(int(rx, 16) for _, rx in queues)}"


def watch(
    host,
    samples,
    interval,
    *,
    probe_controls=False,
    require_stock=False,
    require_ble=False,
    require_no_stock_bt=False,
    prior_boot=None,
    save_boot=None,
    trial_session=None,
):
    previous = None
    previous_luci = None
    first_ble = None
    initial_memory = None
    failed = False
    probes = ()
    if probe_controls or require_stock or require_ble or require_no_stock_bt:
        probes = (("LUCI", luci_volume), ("controller", playback))
    for i in range(samples):
        if i:
            time.sleep(interval)
        details = []
        try:
            status = ssh_status(host)
            current = parse_session(status)
            if trial_session is not None:
                # The earlier failed restart reached 6,948 KiB by the first
                # sample. Use conservative trial limits, even on a new boot.
                memory = re.findall(r"^ANON (\d+)$", status, re.MULTILINE)
                if current.change(trial_session) != "same session":
                    print("Boot or handler changed during the rollback check.")
                    return 1
                if len(memory) != 1 or not int(memory[0]):
                    print("Missing or ambiguous LUCI anonymous memory.")
                    return 1
                anon = int(memory[0])
                if initial_memory is None:
                    initial_memory = anon
                if anon >= 4096 or anon - initial_memory >= 1024:
                    print(f"LUCI trial memory limit reached ({anon} KiB).")
                    return 1
            if (
                prior_boot is not None
                and hashlib.sha256(current.boot.bytes).digest() == prior_boot
            ):
                details.append("still on the recorded boot")
                failed = True
            change = current.change(previous) if previous else "baseline"
            failed |= previous is not None and change != "same session"
            previous = current
            details.append(
                f"{change} up={current.uptime:.1f}s pid={current.pid} "
                f"stock_hci_threads={current.hci_threads}"
            )
            mem = re.search(
                r"^LUCI (\d+) (\d+) (\d+) (\d+) (\d+) (\d+) (\d+)$",
                status,
                re.MULTILINE,
            )
            if not mem:
                raise ValueError("missing LUCI counters")
            pid, ticks, rss, threads, fds, free, kills = map(int, mem.groups())
            details.append(
                f"luci_pid={pid} rss_kib={rss} threads={threads} fds={fds} "
                f"free_kib={free} oom_kills={kills}"
            )
            if not pid:
                details.append("LUCI missing")
            elif previous_luci and previous_luci != (pid, ticks) and change != "reboot":
                details.append("LUCI replaced")
                failed = True
            previous_luci = (pid, ticks)
            failed |= not pid or kills > 0
            details.extend(activity(status))
            if require_stock and current.hci_threads != 1:
                details.append("expected one stock HCI worker")
                failed = True
            if require_no_stock_bt and current.hci_threads:
                # Cold boot with stock Bluetooth disabled starts no HCI worker.
                # The local BLE peer connects before the mode is read.
                details.append("unexpected stock HCI worker")
                failed = True
            if require_stock or require_ble or require_no_stock_bt:
                inodes = re.findall(r"^BLE_INODE ([1-9]\d*)$", status, re.MULTILINE)
                counts = re.findall(r"^BLE (\d+)$", status, re.MULTILINE)
                if len(inodes) != 1 or counts != ["1"]:
                    details.append("missing or ambiguous local BLE control socket")
                    failed = True
                elif first_ble is None:
                    first_ble = inodes[0]
                elif first_ble != inodes[0]:
                    details.append("local BLE control socket replaced")
                    failed = True
            listeners = re.search(r"^LISTEN (\d+) (\d+)$", status, re.MULTILINE)
            if not listeners:
                raise ValueError("missing listener counts")
            for port, count in zip((7777, 50007), listeners.groups(), strict=True):
                if int(count) == 0:
                    details.append(f"no listener on {port}")
                    failed = True
        except (OSError, ValueError, subprocess.SubprocessError):
            failed = True
            details.append("SSH session unavailable")
        for label, probe in probes:
            try:
                details.append(f"{label} {probe(host)}")
            except MissingVolumeReply:
                failed = True
                details.append(
                    "LUCI subscribed, no valid 0x40 reply. "
                    "Check for another LUCI client on the same IP"
                )
            except (OSError, ValueError) as err:
                failed = True
                details.append(f"{label} unavailable ({type(err).__name__})")
        print(time.strftime("%H:%M:%S"), *details, sep=" | ", flush=True)
        if trial_session is not None and failed:
            return 1
    if save_boot and not failed and previous:
        try:
            fd = os.open(save_boot, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            with os.fdopen(fd, "wb") as file:
                file.write(
                    b"LS9-boot-v1 " + hashlib.sha256(previous.boot.bytes).digest()
                )
        except OSError:
            print("Could not create a new boot record.")
            return 1
    return int(failed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host")
    parser.add_argument(
        "--probe-controls",
        action="store_true",
        help="also query LUCI volume and controller playback",
    )
    parser.add_argument("--samples", type=int, default=1)
    bluetooth = parser.add_mutually_exclusive_group()
    bluetooth.add_argument(
        "--require-ble",
        action="store_true",
        help="check both controls and BLE socket continuity regardless of HCI",
    )
    bluetooth.add_argument(
        "--require-stock",
        action="store_true",
        help="require BLE continuity, both controls and one stock HCI worker",
    )
    bluetooth.add_argument(
        "--require-no-stock-bt",
        action="store_true",
        help="require BLE continuity, both controls and no stock HCI worker",
    )
    parser.add_argument("--interval", type=int, default=10)
    boot = parser.add_mutually_exclusive_group()
    boot.add_argument(
        "--save-boot", type=Path, help="save a private digest before a planned reboot"
    )
    boot.add_argument(
        "--after-boot", type=Path, help="require a different boot from the saved one"
    )
    args = parser.parse_args()
    if args.samples < 1 or args.interval < 1:
        parser.error("samples and interval must be positive")
    prior = None
    if args.after_boot:
        try:
            record = args.after_boot.read_bytes()
        except OSError:
            parser.exit(1, "Could not read boot record.\n")
        if record[:-32] != b"LS9-boot-v1 ":
            parser.error("invalid boot record")
        prior = record[-32:]
    return watch(
        args.host,
        args.samples,
        args.interval,
        probe_controls=args.probe_controls,
        require_stock=args.require_stock,
        require_ble=args.require_ble,
        require_no_stock_bt=args.require_no_stock_bt,
        prior_boot=prior,
        save_boot=args.save_boot,
    )


if __name__ == "__main__":
    raise SystemExit(main())
