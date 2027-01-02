"""Regression tests for the group-2/3 command scanner.

An early version of `scan` skipped only *known* sets. Group 3 turned out to
contain undocumented triplets, and because an empty-payload set writes 0, a
real scan of a live A100 silently zeroed two settings (get 0x06 was 6 -> 0,
get 0x10 was 1 -> 0). The scanner now infers sets from the triplet layout
(get=N, reply=N+1, set=N+2) and refuses to probe them.
"""

from __future__ import annotations

import json
import socket
import struct
import threading

# Triplets as observed on a real A100 during the scan that caused the incident.
DEVICE_TRIPLETS = {0x06: 6, 0x09: 0, 0x0C: 0, 0x10: 1}


def _fake_speaker(cli, state, writes):
    """A minimal port-50007 speaker with triplets and cross-client chatter."""
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    srv.listen(16)

    background = [(2, 0x38, json.dumps({"Name": "x"}).encode())]

    def serve():
        while True:
            try:
                conn, _ = srv.accept()
            except OSError:
                return
            with conn:
                conn.settimeout(1.0)
                try:
                    while True:
                        hdr = cli._recvn(conn, 2)
                        if len(hdr) < 2:
                            break
                        ln = struct.unpack(">H", hdr)[0]
                        body = cli._recvn(conn, ln)
                        group = struct.unpack(">H", body[0:2])[0]
                        cmd, payload = body[2], body[3:]
                        out = []
                        if group == 3 and cmd in state:
                            val = {"value": state[cmd], "ID": ""}
                            out.append((3, cmd + 1, json.dumps(val).encode()))
                        elif group == 3 and (cmd - 2) in state:
                            base = cmd - 2
                            state[base] = payload[0] if payload else 0
                            writes.append((cmd, state[base]))
                            val = {"value": state[base], "ID": ""}
                            out.append((3, base + 1, json.dumps(val).encode()))
                        out.extend(background)
                        for og, oc, op in out:
                            b = struct.pack(">H", og) + bytes([oc]) + op
                            conn.sendall(struct.pack(">H", len(b)) + b)
                except Exception:
                    pass

    threading.Thread(target=serve, daemon=True).start()
    return srv.getsockname()[1]


def test_scan_never_writes_to_undocumented_triplets(cli, capsys):
    state = dict(DEVICE_TRIPLETS)
    writes: list = []
    cli.PORT = _fake_speaker(cli, state, writes)

    cli.scan("127.0.0.1", 3, 0x00, 0x20, delay=0, timeout=0.05)
    out = capsys.readouterr().out

    assert writes == [], f"scan wrote to the device: {writes}"
    assert state == DEVICE_TRIPLETS, "scan changed device state"
    # The sets that the real incident hit must be skipped. Firmware V44 analysis
    # put them on the explicit blocklist, so either skip reason is acceptable.
    for set_cmd, get_cmd in ((0x08, 0x06), (0x12, 0x10)):
        assert (
            f"{set_cmd:#04x}  (skipped: inferred SET of the {get_cmd:#04x}" in out
            or f"{set_cmd:#04x}  (skipped: known set/action)" in out
        )
    # Sets that only the triplet inference knows about are still skipped.
    assert "sets inferred and skipped" in out


def test_scan_filters_other_clients_traffic(cli, capsys):
    """The speaker fans replies to every connection; that isn't our data."""
    state = dict(DEVICE_TRIPLETS)
    cli.PORT = _fake_speaker(cli, state, [])
    cli.scan("127.0.0.1", 3, 0x00, 0x10, delay=0, timeout=0.05)
    out = capsys.readouterr().out
    assert "background frames from other clients" in out
    # group-2 chatter must never be attributed to a group-3 probe
    assert "group=2" not in out


def test_scan_skips_documented_sets_without_inference(cli, monkeypatch):
    """A sweep that starts past the get cannot infer the set."""
    probed = []
    monkeypatch.setattr(
        cli, "probe", lambda host, g, cmd, timeout: probed.append(cmd) or []
    )
    # 0x2F stores a preset and answers with the list (0x31), so neither
    # inference nor the N-1 check would stop it.
    cli.scan("test", 2, 0x2F, 0x2F, delay=0)
    for cmd in (0x30, 0x33, 0x36, 0x39, 0x3C, 0x3F, 0x58):
        cli.scan("test", 3, cmd, cmd, delay=0)
    assert probed == []


def test_request_ignores_same_reply_cmd_from_other_group(cli, monkeypatch):
    client, speaker = socket.socketpair()
    monkeypatch.setattr(cli.socket, "create_connection", lambda *a, **k: client)
    with speaker:
        speaker.sendall(
            cli.build_frame(2, 0x57, b"\x05") + cli.build_frame(3, 0x57, b"\x01")
        )
        assert cli.request("test", 3, 0x56, 0x57) == 1
