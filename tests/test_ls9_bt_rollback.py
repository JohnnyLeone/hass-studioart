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
