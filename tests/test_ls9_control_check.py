"""Offline recovery checks. Never open a speaker connection."""

import sys
from pathlib import Path
from unittest.mock import MagicMock

import pytest


@pytest.fixture
def check(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1]))
    from tools import ls9_control_check

    return ls9_control_check


def sample(boot=1, up=42, pid=1070, start=2612, hci=1):
    return (
        f"CONNECTED!!>CONTROL 00000000-0000-0000-0000-{boot:012d} "
        f"{up}.50 {pid} {start} {hci}\nLUCI 1046 2050 2908 11 23 128704 0\nLISTEN 1 1\n"
    )


def test_boot_and_process_identity_are_separate(check):
    first = check.parse_session(sample())
    for record, change in (
        (sample(boot=2, up=70), "reboot"),
        (sample(up=1), "reboot"),
        (sample(pid=1234), "service replaced"),
        (sample(start=2613), "service replaced"),
        (sample(up=48, hci=0), "same session"),
    ):
        assert check.parse_session(record).change(first) == change
    with pytest.raises(ValueError):
        check.parse_session(sample().replace("1070", "1070 3391"))


def test_recorded_boot_requires_real_reboot(check, monkeypatch, tmp_path, capsys):
    record = tmp_path / "boot"
    monkeypatch.setattr(check, "ssh_status", lambda host: sample())
    argv = ["check", "test", "--save-boot", str(record)]
    monkeypatch.setattr(sys, "argv", argv)
    assert check.main() == 0
    assert not record.stat().st_mode & 0o077
    assert b"00000000-" not in record.read_bytes()
    assert check.main() == 1
    argv[2] = "--after-boot"
    monkeypatch.setattr(check, "ssh_status", lambda host: sample(pid=1234))
    assert check.main() == 1
    assert "still on the recorded boot" in capsys.readouterr().out
    monkeypatch.setattr(check, "ssh_status", lambda host: sample(boot=2))
    assert check.main() == 0
    record.write_bytes(b"broken")
    with pytest.raises(SystemExit):
        check.main()


def test_volume_waits_for_handshake_and_ignores_pushes(check, monkeypatch):
    peer = MagicMock()
    monkeypatch.setattr(check.revox_cli, "event_connect", lambda _: peer)
    sent = peer.__enter__.return_value.sendall

    def frames():
        yield 0x40, 1, b"99"
        sent.assert_not_called()
        yield 3, 1, b""
        sent.assert_called_once_with(check.revox_cli.build_event_frame(0x40, version=1))
        yield 0x40, 0, b"7"
        yield 0x40, 2, b"0"
        yield 0x40, 1, b"20"

    replies = frames()
    monkeypatch.setattr(check.revox_cli, "read_event_frame", lambda _: next(replies))
    assert check.luci_volume("test") == 20


@pytest.mark.parametrize("subscribed", [False, True])
def test_missing_volume_reply_reports_the_failed_stage(
    check, monkeypatch, capsys, subscribed
):
    monkeypatch.setattr(
        check, "ssh_status", lambda _: sample() + "BLE 1\nBLE_INODE 55\n"
    )
    monkeypatch.setattr(check, "playback", lambda _: "source=19 state=0 volume=20")
    monkeypatch.setattr(check.revox_cli, "event_connect", lambda _: MagicMock())
    frames = [(3, 1, b""), (0x40, 0, b"20")] if subscribed else []
    monkeypatch.setattr(
        check.revox_cli,
        "read_event_frame",
        MagicMock(side_effect=[*frames, TimeoutError("private")]),
    )
    assert check.watch("test", 1, 0, require_stock=True) == 1
    log = capsys.readouterr().out
    assert ("0x40" in log) == subscribed
    assert ("same IP" in log) == subscribed
    assert "private" not in log and "LUCI 20" not in log


def test_outage_and_reboot_are_reported_even_if_controls_recover(
    check, monkeypatch, capsys
):
    responses = iter([sample(), "", sample(boot=2, up=80)])
    monkeypatch.setattr(check, "ssh_status", lambda _: next(responses))
    monkeypatch.setattr(
        check, "luci_volume", MagicMock(side_effect=[20, TimeoutError(), 21])
    )
    monkeypatch.setattr(
        check.revox_cli,
        "request",
        lambda *_: {
            "source": 19,
            "state": 0,
            "volume": 20,
            "title": "private metadata",
        },
    )
    assert check.watch("test", 3, 0, probe_controls=True) == 1
    log = capsys.readouterr().out
    assert "session unavailable" in log and "LUCI unavailable" in log
    assert "reboot" in log and "LUCI 21" in log
    assert "private" not in log and "00000000-" not in log


def test_ssh_uses_pinned_key_and_keeps_probing_on_failure(check, monkeypatch, capsys):
    telnet = MagicMock()
    monkeypatch.setattr(check.host_link_log, "telnet", telnet)
    run = MagicMock(
        side_effect=[
            check.subprocess.CalledProcessError(255, "ssh"),
            MagicMock(stdout=sample().split(">")[1]),
        ]
    )
    monkeypatch.setattr(check.subprocess, "run", run)
    monkeypatch.setattr(check, "luci_volume", lambda _: 20)
    monkeypatch.setattr(
        check, "playback", MagicMock(side_effect=ConnectionRefusedError)
    )
    assert check.watch("test", 2, 0, probe_controls=True) == 1
    telnet.assert_not_called()
    args = run.call_args.args[0]
    assert "-oStrictHostKeyChecking=yes" in args
    assert any(arg.endswith("/fw/known_hosts") for arg in args)
    assert args[-2] == "root@test"
    assert run.call_args.kwargs["check"]
    log = capsys.readouterr().out
    assert "SSH session unavailable" in log and "baseline up=42.5s" in log
    assert log.count("LUCI 20 | controller unavailable (ConnectionRefusedError)") == 2
    assert "00000000-" not in log


@pytest.mark.parametrize(
    ("counters", "message", "code"),
    [
        ("1046 2050 2920 11 23 128700 0", "rss_kib=2920 threads=11 fds=23", 0),
        ("1046 2051 2908 11 23 128700 0", "LUCI replaced", 1),
        ("0 0 0 0 0 155760 1", "LUCI missing", 1),
        ("1046 2050 2908 11 23 128700 1", "oom_kills=1", 1),
    ],
)
def test_passive_luci_monitor(check, monkeypatch, capsys, counters, message, code):
    second = sample(up=52).split("LUCI")[0] + "LUCI " + counters + "\nLISTEN 1 1\n"
    monkeypatch.setattr(check, "ssh_status", MagicMock(side_effect=[sample(), second]))
    monkeypatch.setattr(check, "playback", MagicMock())
    monkeypatch.setattr(check, "luci_volume", MagicMock())
    assert check.watch("test", 2, 0) == code
    check.playback.assert_not_called()
    check.luci_volume.assert_not_called()
    log = capsys.readouterr().out
    assert "same session" in log and message in log


@pytest.mark.parametrize(
    ("workers", "ble", "code"),
    [(1, "BLE 1", 0), (0, "BLE 1", 1), (2, "BLE 1", 1), (1, "BLE 0", 1), (1, "", 1)],
)
def test_stock_recovery_requires_both_workers_and_controls(
    check, monkeypatch, workers, ble, code
):
    status = sample(hci=workers) + ble + "\nBLE_INODE 55\n"
    monkeypatch.setattr(check, "ssh_status", lambda host: status)
    monkeypatch.setattr(check, "playback", MagicMock(return_value="idle"))
    monkeypatch.setattr(check, "luci_volume", MagicMock(return_value=20))
    assert check.watch("test", 1, 0, require_stock=True) == code
    check.playback.assert_called_once_with("test")
    check.luci_volume.assert_called_once_with("test")


@pytest.mark.parametrize(
    ("second", "code"),
    [("BLE_INODE 456789", 0), ("BLE_INODE 777777", 1), ("BLE_INODE 0", 1), ("", 1)],
)
def test_ble_continuity_without_hci(check, monkeypatch, capsys, second, code):
    baseline = sample() + "BLE 1\nBLE_INODE 456789\n"
    middle = sample(hci=0) + f"BLE 1\n{second}\n"
    monkeypatch.setattr(
        check, "ssh_status", MagicMock(side_effect=[baseline, middle, baseline])
    )
    monkeypatch.setattr(check, "playback", lambda _: "idle")
    monkeypatch.setattr(check, "luci_volume", lambda _: 20)
    assert check.watch("test", 3, 0, require_ble=True) == code
    output = capsys.readouterr().out
    assert "456789" not in output and "777777" not in output
    assert ("socket replaced" in output) == (second == "BLE_INODE 777777")


@pytest.mark.parametrize(
    ("workers", "peer", "code"),
    [
        (0, "BLE 1\nBLE_INODE 55", 0),
        (1, "BLE 1\nBLE_INODE 55", 1),
        (0, "BLE 1\nBLE_INODE 56", 1),
        (0, "BLE 0", 1),
        (0, "", 1),
    ],
)
def test_cold_boot_without_stock_bluetooth(check, monkeypatch, workers, peer, code):
    # p3957 connects the local BLE peer before it reads BT_CONTROLLER.
    baseline = sample(hci=0) + "BLE 1\nBLE_INODE 55\n"
    middle = sample(hci=workers) + peer + "\n"
    monkeypatch.setattr(
        check, "ssh_status", MagicMock(side_effect=[baseline, middle, baseline])
    )
    monkeypatch.setattr(check, "playback", MagicMock(return_value="idle"))
    monkeypatch.setattr(check, "luci_volume", MagicMock(return_value=20))
    assert check.watch("test", 3, 0, require_no_stock_bt=True) == code
    assert check.playback.call_count == check.luci_volume.call_count == 3


def test_missing_tunnel_fails_even_with_a_healthy_process(check, monkeypatch, capsys):
    status = sample().replace("LISTEN 1 1", "LISTEN 1 0")
    monkeypatch.setattr(check, "ssh_status", lambda _: status)
    assert check.watch("test", 1, 0) == 1
    assert "no listener on 50007" in capsys.readouterr().out


def test_activity_aggregates_tcp_queues_without_logging_peers(check):
    status = (
        "PEAK 2920\nCPU 44\nANON 964\nWORKERS 17 7 6 1\nUART rx:123\nUART tx:99\n"
        "TCP 0000000A:00000000\nTCP 00000005:000000ff\nprivate metadata\n"
    )
    assert list(check.activity(status)) == [
        "peak_kib=2920",
        "anon_kib=964",
        "cpu_ticks=44",
        "uart_ticks=17",
        "dispatch_ticks=7",
        "binder_ticks=6",
        "net_ticks=1",
        "uart_rx=123",
        "uart_tx=99",
        "tcp_clients=2",
        "tcp_tx_bytes=15",
        "tcp_rx_bytes=255",
    ]
    assert list(check.activity("")) == [
        "tcp_clients=0",
        "tcp_tx_bytes=0",
        "tcp_rx_bytes=0",
    ]


@pytest.mark.parametrize("connected", [0, 1])
def test_ble_control_and_unnamed_worker_are_separate(check, connected):
    status = f"CPU 5590\nUNNAMED 4992\nBLE {connected}\nWORKERS 1 2 3 4\n"
    counters = list(check.activity(status))
    assert "unnamed_ticks=4992" in counters
    assert f"ble_control_connected={connected}" in counters
    assert "binder_ticks=3" in counters


def test_describe_hides_addresses_and_device_paths():
    import subprocess

    from tools import ls9_control_check as control

    host = "192.0.2.7"
    failed = subprocess.CalledProcessError(255, ["ssh", f"root@{host}", "x"])
    assert control.describe(failed) == "SSH command failed (exit 255)"
    timeout = subprocess.TimeoutExpired(["ssh", f"root@{host}"], 10)
    assert host not in control.describe(timeout)
    busy = OSError(16, "Resource busy", "/dev/cu.usbserial-SERIAL123")
    assert control.describe(busy) == "Resource busy"
    assert control.describe(ValueError("fixed text")) == "fixed text"


def test_describe_keeps_fixed_messages_and_names_local_tools():
    import subprocess

    from tools import ls9_control_check as control

    assert control.describe(OSError("USB disconnected")) == "USB disconnected"
    assert control.describe(TimeoutError()) == "TimeoutError"
    timeout = subprocess.TimeoutExpired(["ioreg", "-a"], 10)
    assert control.describe(timeout) == "ioreg command timed out"
    failed = subprocess.CalledProcessError(1, ["lsof", "/dev/cu.usbserial-X"])
    assert control.describe(failed) == "lsof command failed (exit 1)"
