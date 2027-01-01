"""Read-only rollback rehearsal for the LS9 p3957 Bluetooth boot setting.

Run as python3 -m tools.ls9_bt_rollback. See docs/LS9_BT_ROLLBACK.md.
Only local baseline and stage records can be created. No speaker write or reboot.
"""

import argparse
import binascii
import hashlib
import json
import os
import re
import subprocess
import time
from pathlib import Path
from uuid import UUID

from . import ls9_control_check as control
from . import revox_cli as cli

FIELDS = (b"FriendlyName", b"FwVersion", b"uuid", b"BT_CONTROLLER")
STAGES = ("stock", "disabled", "restored")


def receive(peer, expected, status, deadline):
    def exact(size):
        data = bytearray()
        while len(data) < size:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("LUCI deadline expired")
            peer.settimeout(remaining)
            chunk = peer.recv(size - len(data))
            if not chunk:
                raise ValueError("incomplete LUCI reply")
            data.extend(chunk)
        return bytes(data)

    for _ in range(16):
        header = exact(10)
        payload = exact(int.from_bytes(header[8:], "big"))
        checksum = int.from_bytes(header[6:8], "big")
        if (
            header[:3] != b"\0\0\x02"
            or not checksum
            or checksum != binascii.crc_hqx(header[:6] + header[8:] + payload, 0)
        ):
            raise ValueError("invalid LUCI frame")
        op = int.from_bytes(header[3:5], "big")
        if op not in (3, 0xD0):
            continue
        if op != expected or header[5] != status:
            raise ValueError("unexpected LUCI response")
        return payload
    raise ValueError("missing LUCI response")


def observe(host, name):
    with cli.event_connect(host) as peer:
        deadline = time.monotonic() + 4
        if receive(peer, 3, 1, deadline):
            raise ValueError("unexpected handshake payload")
        values = {}
        for key in FIELDS:
            peer.sendall(cli.build_event_frame(0xD0, b"READ_" + key))
            field, sep, value = receive(peer, 0xD0, 0, deadline).partition(b":")
            if field != key or not sep or not value:
                raise ValueError("missing or mismatched setting")
            values[key] = value
    return snapshot(values, name)


def snapshot(values, name):
    if values[b"FriendlyName"] != name.encode() or values[b"FwVersion"] != b"p3957":
        raise ValueError("unexpected speaker name or firmware")
    try:
        identity = UUID(values[b"uuid"].removeprefix(b"uuid:").decode("ascii"))
        if not identity.int:
            raise ValueError
    except ValueError:
        raise ValueError("invalid speaker identifier") from None
    if values[b"BT_CONTROLLER"] not in (b"3", b"0"):
        raise ValueError("unknown Bluetooth mode")
    return {
        "schema": "ls9-bt-v1",
        "device_sha256": hashlib.sha256(identity.bytes).hexdigest(),
        "firmware": "p3957",
        "BT_CONTROLLER": values[b"BT_CONTROLLER"].decode(),
    }


def rehearse(host, name, path, *, save):
    current = observe(host, name)
    if observe(host, name) != current:
        raise ValueError("inconsistent results across connections")
    if save:
        if current["BT_CONTROLLER"] != "3":
            raise ValueError("only a stock mode 3 baseline can be saved")
        save_private(path, current)
    return compare(current, path)


def save_private(path, data):
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    with os.fdopen(fd, "w") as file:
        json.dump(data, file, indent=2)
        file.write("\n")
        file.flush()
        os.fsync(file.fileno())


def compare(current, path):
    if json.loads(path.read_bytes()) != {**current, "BT_CONTROLLER": "3"}:
        raise ValueError("wrong speaker or invalid stock baseline")
    return current["BT_CONTROLLER"]


def verify_stage(host, name, baseline, history, stage):
    """Record observations only. Never authorize a write based on a receipt."""
    digest = hashlib.sha256(baseline.read_bytes()).hexdigest()
    session = control.parse_session(control.ssh_status(host))
    boot = hashlib.sha256(session.boot.bytes).hexdigest()
    seen = set()
    parent = None
    if stage == "stock" and history.exists():
        raise ValueError("use a new history directory for each trial")

    def receipt(label, kernel):
        return {"stage": label, "baseline": digest, "boot": kernel, "previous": parent}

    for previous in STAGES[: STAGES.index(stage)]:
        record = json.loads((history / f"{previous}.json").read_bytes())
        if not isinstance(record, dict):
            raise ValueError("invalid trial record")
        prior = record.get("boot")
        if (
            not isinstance(prior, str)
            or not re.fullmatch("[0-9a-f]{64}", prior)
            or record != receipt(previous, prior)
            or prior in seen
        ):
            raise ValueError("invalid trial record or baseline mismatch")
        seen.add(prior)
        parent = prior
    if boot in seen:
        raise ValueError("expected a new kernel boot for this stage")
    target = history / f"{stage}.json"
    if target.exists():
        raise ValueError("stage already recorded")

    disabled = stage == "disabled"

    def confirm():
        if rehearse(host, name, baseline, save=False) != ("0" if disabled else "3"):
            raise ValueError("stored mode disagrees with requested stage")
        if hashlib.sha256(baseline.read_bytes()).hexdigest() != digest:
            raise ValueError("baseline changed during verification")

    confirm()
    if control.watch(
        host,
        3 if stage == "stock" else 91,
        10,
        require_stock=not disabled,
        require_no_stock_bt=disabled,
        trial_session=session,
    ):
        raise ValueError("control or service check failed")
    confirm()
    final = control.parse_session(control.ssh_status(host))
    if final.change(session) != "same session":
        raise ValueError("boot or handler changed during final reads")
    if stage == "stock":
        history.mkdir(mode=0o700)
    save_private(target, receipt(stage, boot))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host")
    parser.add_argument("--name", required=True, help="expected speaker name")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--save", type=Path, help="create a private local baseline")
    group.add_argument("--check", type=Path, help="compare two new reads to baseline")
    parser.add_argument("--stage", choices=STAGES, help="verify one boot with --check")
    parser.add_argument("--history", type=Path, help="private trial record directory")
    args = parser.parse_args()
    if bool(args.stage) != bool(args.history) or (args.stage and not args.check):
        parser.error("use --stage and --history together with --check")
    try:
        if args.stage:
            verify_stage(args.host, args.name, args.check, args.history, args.stage)
            print(f"Verified {args.stage} observations. No speaker writes or reboots.")
            return
        mode = rehearse(
            args.host, args.name, args.save or args.check, save=args.save is not None
        )
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"STOP. {control.describe(error)}\n")
    print(f"p3957 identity verified, BT_CONTROLLER={mode} twice. No speaker writes.")
    if mode == "0":
        parser.exit(10, "Restore target is 3. Stop for approval and recovery checks.\n")
    print("Setting matches stock. Check the running services separately.")


if __name__ == "__main__":
    main()
