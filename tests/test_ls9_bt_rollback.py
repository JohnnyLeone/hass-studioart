"""Exercise the rollback reader with a scripted LUCI peer and local files."""

import binascii
import io
import json
from pathlib import Path

import pytest


def frame(op, status, data=b""):
    header = bytes([0, 0, 2, 0, op, status])
    body = len(data).to_bytes(2, "big") + data
    crc = binascii.crc_hqx(header + body, 0)
    return header + crc.to_bytes(2, "big") + body


IDENTITY = b"uuid:00000000-0000-0000-0000-000000000001"
ACK = frame(3, 1)


def transcript(mode=b"3", identity=IDENTITY, fw=b"p3957", name=b"Test"):
    return (
        ACK
        + frame(0x40, 1, b"20")
        + frame(208, 0, b"FriendlyName:" + name)
        + frame(208, 0, b"FwVersion:" + fw)
        + frame(208, 0, b"uuid:" + identity)
        + frame(208, 0, b"BT_CONTROLLER:" + mode)
    )


class Peer(io.BytesIO):
    def recv(self, size):
        return self.read(min(3, size))

    def settimeout(self, seconds):
        assert 0 < seconds <= 4

    def sendall(self, data):
        assert self.tell() >= len(ACK)
        assert data[10:] in (
            b"READ_FriendlyName",
            b"READ_FwVersion",
            b"READ_uuid",
            b"READ_BT_CONTROLLER",
        )


@pytest.fixture
def run(monkeypatch, tmp_path):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1]))
    from tools import ls9_bt_rollback as bt

    def check(first, second=None, *, save=False):
        replies = iter([first, second if second is not None else first])
        monkeypatch.setattr(bt.cli, "event_connect", lambda host: Peer(next(replies)))
        return bt.rehearse("unused", "Test", tmp_path / "baseline", save=save)

    return check


def test_rehearsal_never_replaces_baseline(run, tmp_path):
    assert run(transcript(), save=True) == "3"
    path = tmp_path / "baseline"
    original = path.read_bytes()
    assert not path.stat().st_mode & 0o077
    assert IDENTITY[5:] not in original
    with pytest.raises(FileExistsError):
        run(transcript(), save=True)
    # A hypothetical write with an unknown outcome always requires fresh reads.
    assert run(transcript(b"0")) == "0"
    with pytest.raises(ValueError, match="inconsistent"):
        run(transcript(b"0"), transcript())
    assert run(transcript()) == "3"
    assert path.read_bytes() == original
    with pytest.raises(ValueError, match="wrong speaker"):
        run(transcript(identity=IDENTITY[:-1] + b"2"))
    path.write_text(json.dumps({**json.loads(original), "BT_CONTROLLER": "0"}))
    with pytest.raises(ValueError, match="invalid stock"):
        run(transcript(b"0"))


@pytest.mark.parametrize(
    "reply",
    [
        b"",
        frame(3, 2),
        frame(208, 0, b"BT_CONTROLLER:3"),
        ACK + frame(208, 2, b"FriendlyName:Test"),
        ACK + frame(208, 0, b"Test"),
        ACK + frame(0x40, 1, b"20") * 16,
        transcript()[:-1],
        transcript()[:-1] + b"0",
        ACK[:6] + b"\0\0" + transcript()[8:],
        transcript(fw=b"p3958"),
        transcript(name=b"Wrong"),
        transcript(identity=b"invalid"),
        transcript(identity=IDENTITY[:-1] + b"0"),
        transcript(b"0"),
        transcript(b"1"),
        transcript(b"3\0"),
    ],
)
def test_refuse_uncertain_baseline(run, tmp_path, reply):
    with pytest.raises(ValueError):
        run(reply, save=True)
    assert not (tmp_path / "baseline").exists()


@pytest.mark.parametrize(
    ("applied", "lost_ack"), [(True, False), (True, True), (False, True)]
)
def test_restore_packet_and_uncertain_outcome(run, monkeypatch, applied, lost_ack):
    from tools import revox_cli as cli

    assert run(transcript(), save=True) == "3"
    assert run(transcript(b"0")) == "0"
    mode = b"0"
    writes = []

    class Store(Peer):
        def sendall(self, data):
            nonlocal mode
            if data == cli.build_event_frame(208, b"READ_BT_CONTROLLER"):
                response = frame(208, 0, b"BT_CONTROLLER:" + mode)
            else:
                assert data == cli.build_event_frame(208, b"WRITE_BT_CONTROLLER,3")
                writes.append(data)
                if applied:
                    mode = b"3"
                response = b"" if lost_ack else frame(208, 0, b"OK")
            self.seek(0)
            self.truncate()
            self.write(response)
            self.seek(0)

    monkeypatch.setattr(cli, "event_connect", lambda host: Store())
    cli.nvwrite("unused", "BT_CONTROLLER", "3", force=True)
    assert len(writes) == 1
    assert run(transcript(mode)) == ("3" if applied else "0")


@pytest.fixture
def trial(run, tmp_path, monkeypatch):
    from tools import ls9_bt_rollback as bt

    run(transcript(), save=True)
    state = {"mode": b"3", "boot": 1, "stock": 1, "anon": 1000, "calls": 0}
    history = tmp_path / "trial"

    def status(host):
        state["calls"] += 1
        stock = state["stock"]
        return (
            f"CONTROL 00000000-0000-0000-0000-{state['boot']:012d} 50.0 10 30 {stock}\n"
            "LUCI 11 31 2900 11 20 120000 0\nLISTEN 1 1\n"
            f"BLE {stock}\nANON {state['anon']}\n"
        ) + ("BLE_INODE 2345\n" if stock else "")

    monkeypatch.setattr(
        bt.cli, "event_connect", lambda _: Peer(transcript(state["mode"]))
    )
    monkeypatch.setattr(bt.control, "ssh_status", status)
    monkeypatch.setattr(bt.control, "luci_volume", lambda _: 19)
    monkeypatch.setattr(bt.control, "playback", lambda _: "source=1 state=0 volume=19")
    monkeypatch.setattr(bt.control.time, "sleep", lambda _: None)

    def verify(stage):
        bt.verify_stage("unused", "Test", tmp_path / "baseline", history, stage)

    return verify, state, history


def test_rehearse_three_distinct_boot_stages(trial):
    verify, state, history = trial
    verify("stock")
    assert state["calls"] == 5
    with pytest.raises(ValueError, match="new history"):
        verify("stock")
    state.update(mode=b"0")
    with pytest.raises(ValueError, match="new kernel"):
        verify("disabled")
    state.update(boot=2)
    with pytest.raises(ValueError, match="service"):
        verify("disabled")
    state.update(stock=0, calls=0)
    verify("disabled")
    assert state["calls"] == 93
    state.update(mode=b"3")
    for boot in [1, 2]:
        state.update(boot=boot)
        with pytest.raises(ValueError, match="new kernel"):
            verify("restored")
    state.update(boot=3, stock=1, calls=0)
    verify("restored")
    assert state["calls"] == 93
    for stage in ("stock", "disabled", "restored"):
        path = history / f"{stage}.json"
        assert not path.stat().st_mode & 0o077
        assert b"00000000-" not in path.read_bytes()
    with pytest.raises(ValueError, match="already recorded"):
        verify("restored")


def test_wrong_or_missing_history_is_inconclusive(trial):
    verify, state, history = trial
    verify("stock")
    state.update(boot=2)
    with pytest.raises(FileNotFoundError):
        verify("restored")
    with pytest.raises(ValueError, match="stored mode"):
        verify("disabled")
    path = history / "stock.json"
    path.write_text(json.dumps({**json.loads(path.read_bytes()), "baseline": "other"}))
    with pytest.raises(ValueError, match="mismatch"):
        verify("disabled")
    assert not (history / "disabled.json").exists()


@pytest.mark.parametrize(
    ("failure", "guard"),
    [
        ("growth", "control or service check failed"),
        ("high", "control or service check failed"),
        ("missing", "control or service check failed"),
        ("mode", "stored mode disagrees with requested stage"),
        ("reboot", "boot or handler changed during final reads"),
    ],
)
def test_failed_monitor_does_not_issue_record(trial, monkeypatch, failure, guard):
    from tools import ls9_bt_rollback as bt

    verify, state, history = trial
    original = bt.control.ssh_status

    def status(host):
        if state["calls"] == 1 and failure == "high":
            state["anon"] = 6948
        if state["calls"] == 2:
            if failure == "growth":
                state["anon"] += 1024
            if failure == "missing":
                state["anon"] = ""
            if failure == "mode":
                state["mode"] = b"0"
        if state["calls"] == 4 and failure == "reboot":
            state["boot"] = 2
        return original(host)

    monkeypatch.setattr(bt.control, "ssh_status", status)
    with pytest.raises(ValueError, match=guard):
        verify("stock")
    assert not history.exists()
