"""Risky revox_cli commands must stop before any connection unless forced."""

import pytest

SENDERS = ("send_cmd", "send_raw", "send_bin", "request", "event_op", "event_query")

RISKY = [
    ["nvwrite", "hostpresent", "0"],
    ["nvwrite", "BT_CONTROLLER", "0"],
    ["cmd", "factoryreset"],
    ["cmd", "update"],
    ["cmd", "OTAmode 0"],
    ["cmd", "usetesturl 4321"],
    ["cmd", "batpin 1"],
    ["cmd", "setwlan net secret"],
    ["cmd", "Libre_WAC"],
    ["cmd", "Libre_WIFI"],
    ["cmd", "Libre_LAN"],
    ["cmd", "telnet"],
    ["cmd", "opentelnet"],
    ["cmd", "closetelnet"],
    ["cmd", "D83master"],
    ["cmd", "D83slave"],
    ["cmd", "FactoryReset"],
    ["cmd", "keyvalue 13"],
    ["cmd", "keyvalue +269"],
    ["cmd", "keyvalue 35"],
    ["cmd", "play\r\ncmd factoryreset"],
    ["source", "aux\ncmd update"],
    ["url", "http://example.invalid/\rcmd update"],
    ["raw", "cmd factoryreset"],
    ["raw", "cmdfactoryreset"],
    ["raw", "factoryreset"],
    ["bin", "2", "0x52", "1"],
    ["bin", "2", "0x46", "1"],
    ["bin", "2", "0x4d", "1"],
    ["get", "2", "0x52"],
    ["fw-update"],
    ["event-op", "0x96", "1"],
    ["event-op", "0x41", "usbf,0,0,0"],
    ["event-op", "0x44"],
    ["event-op", "0x7d", "net,secret"],
    ["event-op", "0x7f"],
    ["event-op", "0x8e"],
    ["event-op", "0xd3", "start"],
    ["event-op", "0xee", "0,0,0,0"],
    ["event-op", "0xfa", "0"],
    ["event-op", "0x70", "cmd factoryreset"],
    ["event-op", "0xd0", "WRITE_hostpresent,0"],
    ["event-op", "0xd1", "BTOUT"],
    ["event-op", "0xd1", "CLEARALL"],
]

SAFE = [
    ["volume", "30"],
    ["next"],
    ["prev"],
    ["power"],
    ["source", "aux"],
    ["url", "http://example.invalid/update.mp3"],
    ["cmd", "volume 55"],
    ["cmd", "playstate"],
    ["cmd", "getpreset 1"],
    ["cmd", "keyvalue 31"],
    ["raw", "SETSTEREO"],
    ["restart"],
    ["bin", "2", "0x4d", "0"],
    ["bin", "2", "0x4d", "2"],
    ["bin", "2", "0x36", "1"],
    ["get", "2", "0x37"],
    ["get", "2", "0x44"],
    ["event-op", "0x97"],
    ["event-op", "0xd0", "READ_FwVersion"],
    ["event-op", "0xd1", "GETLOCALBTADDR"],
    ["readq", "READ_fwdownload_xml"],
]


@pytest.fixture
def run(cli, monkeypatch):
    sent = []

    def no_connection(*args, **kwargs):
        raise AssertionError("unexpected connection")

    monkeypatch.setattr(cli.socket, "create_connection", no_connection)
    for name in SENDERS:
        monkeypatch.setattr(
            cli, name, lambda *args, _name=name, **kw: sent.append((_name, *args[1:]))
        )

    def invoke(*args):
        sent.clear()
        monkeypatch.setattr("sys.argv", ["revox_cli.py", "unused", *args])
        return cli.main(), list(sent)

    return invoke


def test_link_access_and_update_items_are_guarded(cli):
    for name in (
        "hostpresent",
        "CRCenable",
        "LSHOST",
        "HostUiEnabled",
        "MCULatency",
        "LUCIBLE",
        "telnet",
        "LuciTcpConnectionLimit",
        "fwdownload_xml",
        "fwupdate_link",
        "otaupdate_link",
        "ScheduledUpdateTime",
        "HTTPHost",
        "FwVersion",
        "MCUVersion",
        "activeinterface",
        "wifiband",
        "Country",
        "AutoWac",
        "HN_SSID_0",
        "HN_PASSPHRASE_0",
        "CustomerId",
        "Serial_num",
        "ACPpresent",
        "spdif",
    ):
        assert name in cli.NV_DANGEROUS, name
    assert "LED_INTENSITY" not in cli.NV_DANGEROUS


@pytest.mark.parametrize("args", RISKY)
def test_risky_command_is_refused(run, capsys, args):
    assert run(*args) == (1, [])
    out = capsys.readouterr().out
    assert "--force" in out
    assert "secret" not in out


@pytest.mark.parametrize("args", [a for a in RISKY if a[0] != "nvwrite"])
def test_force_allows_risky_command(run, args):
    status, sent = run(*args, "--force")
    assert status == 0 and len(sent) == 1
    assert "--force" not in repr(sent)


@pytest.mark.parametrize("args", SAFE)
def test_ordinary_command_still_runs(run, args):
    status, sent = run(*args)
    assert status == 0 and len(sent) == 1


def test_force_flag_is_not_sent_as_payload(run):
    assert run("event-op", "0x96", "--force") == (0, [("event_op", 0x96, b"")])
    assert run("cmd", "--force", "update") == (0, [("send_cmd", "update")])


@pytest.mark.parametrize("extra", [[], ["--force"]])
def test_readq_only_reads(run, extra):
    assert run("readq", "WRITE_LED_INTENSITY,5", *extra) == (1, [])


def test_nvwrite_exit_status(cli, run, monkeypatch):
    assert run("nvwrite", "NotAnItem", "1")[0] == 1

    class Store:
        def __enter__(self):
            return self

        def __exit__(self, *exc):
            return False

        def sendall(self, data):
            pass

        def settimeout(self, value):
            pass

    monkeypatch.setattr(cli, "event_connect", lambda host: Store())
    monkeypatch.setattr(cli, "_nv_read_one", lambda s, name: "1")
    monkeypatch.setattr(cli, "read_event_frame", lambda s: (0xD0, 1, b"ok"))
    assert run("nvwrite", "hostpresent", "1", "--force")[0] == 0
    assert run("nvwrite", "LED_INTENSITY", "5")[0] == 0
