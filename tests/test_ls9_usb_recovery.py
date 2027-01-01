"""USB checks use synthetic metadata, simulated UART traffic and optional V44."""

import binascii
import json
from pathlib import Path

import pytest


@pytest.fixture
def usb(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).parents[1]))
    from tools import ls9_usb_recovery

    return ls9_usb_recovery


def test_usb_identity(usb):
    port = "/dev/cu.usbserial-example"
    adapter = {
        "IOObjectClass": "IOUSBHostDevice",
        "idVendor": 0x403,
        "idProduct": 0x6001,
        "USB Product Name": "REVOXA100",
        "IORegistryEntryChildren": [{"IOCalloutDevice": port}],
    }
    assert usb.inventory([adapter]) == ({port}, False)
    assert usb.inventory([{**adapter, "USB Product Name": "Generic"}]) == (set(), False)
    boot = {**adapter, "idVendor": 0x1286, "idProduct": 0x8174}
    assert usb.inventory([boot]) == (set(), True)
    assert usb.inventory([adapter, boot]) == ({port}, True)


def device(entry, ids, *children):
    return {
        "IOObjectClass": "IOUSBHostDevice",
        "IORegistryEntryID": entry,
        "idVendor": ids[0],
        "idProduct": ids[1],
        "USB Serial Number": "private",
        "IORegistryEntryChildren": list(children),
    }


def test_watch_reenumeration_without_serial_access(usb, monkeypatch, capsys):
    interface = {"IOObjectClass": "IOUSBHostInterface", "bInterfaceSubClass": 255}
    ftdi = device(11, (0x403, 0x6001), interface)
    candidate = device(12, usb.MARVELL)
    complete = device(12, usb.MARVELL, interface)
    # A nested device may also appear as a root in the ioreg forest.
    hub = device(10, (0x04E2, 0x0800), complete)
    assert usb.attachments([hub, complete]) == {
        10: ((0x04E2, 0x0800), set()),
        12: (usb.MARVELL, {255}),
    }

    linux = device(13, (0x1234, 0x0D02))
    frames = iter(
        [[ftdi], [ftdi, candidate], [ftdi, hub, complete], [ftdi, linux], [ftdi]]
    )
    ticks = iter([0, 0, 0.25, 0.5, 0.75, 1])
    monkeypatch.setattr(usb, "registry", lambda: next(frames))
    monkeypatch.setattr(usb, "run", lambda *args: pytest.fail("opened serial port"))
    monkeypatch.setattr(usb.time, "monotonic", lambda: next(ticks))
    monkeypatch.setattr(usb.time, "sleep", lambda seconds: None)
    monkeypatch.setattr("sys.argv", ["usb", "--watch", "1"])
    usb.main()
    text = capsys.readouterr().out
    assert "baseline 0403:6001 subclass=ff" in text
    assert "0403:6001 candidate" not in text
    assert "attached 1286:8174 candidate only subclass=unknown" in text
    assert text.count("updated 1286:8174 candidate only subclass=ff") == 1
    assert "removed 1286:8174" in text
    assert "attached 1234:0d02 matches Linux PID only" in text
    assert "5 snapshots." in text
    assert "Boot mode unverified" in text and "private" not in text


def test_watch_never_combines_with_serial_commands(usb, monkeypatch):
    for args in (
        ["--watch", "0"],
        ["--watch", "1", "--controller"],
        ["--watch", "1", "--check", "baseline", "--name", "test"],
    ):
        monkeypatch.setattr("sys.argv", ["usb", *args])
        with pytest.raises(SystemExit) as result:
            usb.main()
        assert result.value.code == 2


def frame(body, *, status=0):
    head = bytes([170, 170, 2, 0, 208, status])
    payload = len(body).to_bytes(2, "big") + body
    crc = binascii.crc_hqx(head + payload, 0)
    return head + crc.to_bytes(2, "big") + payload


def test_uart_requires_one_checked_reply(usb):
    key = b"BT_CONTROLLER"
    good = frame(b"BT_CONTROLLER:3")
    assert good[:10].hex() == "aaaa0200d0000536000f"
    assert usb.value(b"echo READ_BT_CONTROLLER\r\n" + good, key) == b"3"
    for data in (
        b"BT_CONTROLLER:3",
        good + good,
        good[:-1],
        good[:-1] + b"0",
        good[:6] + b"\0\0" + good[8:],
        frame(b"BT_CONTROLLER:3", status=2),
        frame(b"Other:3"),
    ):
        with pytest.raises(ValueError):
            usb.value(data, key)


def test_controller_only(usb):
    replies = {b"help": b"help libre getvalue", b"getvalue": b"MCU version  :V44\r\n"}
    assert usb.check(replies.__getitem__, None, None) is None
    replies[b"getvalue"] = b"MCU version  :V43\r\n"
    with pytest.raises(ValueError):
        usb.check(replies.__getitem__, None, None)


@pytest.mark.parametrize(
    "case", ["stock", "disabled", "drift", "lost", "busy", "stuck"]
)
def test_check_and_cleanup(usb, tmp_path, case):
    fields = {
        b"FriendlyName": b"Test",
        b"FwVersion": b"p3957",
        b"uuid": b"uuid:00000000-0000-0000-0000-000000000001",
        b"BT_CONTROLLER": b"3",
    }
    path = tmp_path / "baseline"
    path.write_text(json.dumps(usb.bt.snapshot(fields, "Test")))
    if case == "disabled":
        fields[b"BT_CONTROLLER"] = b"0"
    calls = []

    def query(command):
        calls.append(command)
        if command == b"help":
            return b"help libre getvalue"
        if command == b"getvalue":
            return b"MCU version  :V44\r\n"
        if command in (b"libre openlog", b"libre closelog"):
            return b""
        assert command.startswith(b"libre get 208 READ_")
        if b"libre openlog" not in calls:
            return command + (b"Ls9 drv tx:" if case == "busy" else b"")
        if b"libre closelog" in calls:
            return command + (b"\xaa\xaa" if case == "stuck" else b"")
        key = command.split(b"READ_")[1]
        if case == "lost":
            return command
        response = frame(key + b":" + fields[key])
        if case == "drift" and key == b"BT_CONTROLLER":
            fields[key] = b"0"
        return response

    if case in ("stock", "disabled"):
        assert usb.check(query, "Test", path) == ("3" if case == "stock" else "0")
    else:
        with pytest.raises(ValueError):
            usb.check(query, "Test", path)
    if case == "busy":
        assert b"libre openlog" not in calls and b"libre closelog" not in calls
    else:
        assert calls[-2:] == [b"libre closelog", usb.VERSION]


def test_v44_service_commands(usb):
    """Stop at the real UART serializer. Record RAM writes for the log switches."""
    image = Path(__file__).parents[1] / "fw/host-images/A100_ATMEL_host.bin"
    if not image.is_file():
        pytest.skip("optional private A100 controller image absent")
    uc = pytest.importorskip("unicorn")
    from unicorn.arm_const import UC_ARM_REG_LR as lr
    from unicorn.arm_const import UC_ARM_REG_PC as pc
    from unicorn.arm_const import UC_ARM_REG_R0 as r0
    from unicorn.arm_const import UC_ARM_REG_R1 as r1
    from unicorn.arm_const import UC_ARM_REG_R2 as r2
    from unicorn.arm_const import UC_ARM_REG_R3 as r3

    from tools.a100_emu import Board

    # Stub only the formatter. V44 has no LS9 peer to answer requests.
    board = Board(image.read_bytes())
    machine = board.uc
    versions = []
    power_flags = []
    machine.mem_write(0x20000151, b"\x03")  # main state
    machine.mem_write(0x20001BC7, b"\x01")  # separate diagnostic byte

    def formatter(m, addr, size, context):
        label = bytes(m.mem_read(m.reg_read(r0), 16))
        if label.startswith(b"MCU version"):
            versions.append(m.reg_read(r1))
        if label.startswith(b"powerflag"):
            power_flags.append(m.reg_read(r1))
        m.reg_write(pc, m.reg_read(lr))

    machine.hook_add(uc.UC_HOOK_CODE, formatter, begin=0x3BAB8, end=0x3BABA)
    machine.reg_write(lr, 0x3FFF1)
    machine.emu_start(0x32439, 0x3FFF0, timeout=1_000_000, count=20000)
    assert machine.reg_read(pc) == 0x3FFF0
    assert versions == [44] and not board.uart[4]
    assert power_flags == [1]

    for command in [
        *usb.QUERIES.values(),
        b"libre openlog",
        b"libre closelog",
        b"libre reset",
    ]:
        board = Board(image.read_bytes())
        machine = board.uc
        machine.mem_write(0x20006000, command.removeprefix(b"libre ") + b"\0")
        machine.reg_write(r0, 0x20006000)
        machine.reg_write(lr, 0x3FFF1)
        writes = []

        def observe(m, access, addr, size, data, context):
            if not 0x20007000 <= addr < 0x20008000:  # exclude stack
                context.append((addr, size, data))

        machine.hook_add(uc.UC_HOOK_MEM_WRITE, observe, writes)
        if command == b"libre reset":
            # Emulator only. No LS9 responses, no USB device. Advance the
            # millisecond clock after V44 takes its first tick sample.
            board.port[1]["out"] = 0x80
            machine.emu_start(0x2C1C5, 0x3D182, timeout=1_000_000, count=20000)
            assert machine.reg_read(pc) == 0x3D182
            assert board.port[1]["out"] == 0
            machine.mem_write(0x20003A28, (500).to_bytes(4, "little"))
            machine.emu_start(0x3D183, 0x3FFF0, timeout=1_000_000, count=20000)
            assert machine.reg_read(pc) == 0x3FFF0
            assert board.port[1]["out"] == 0x80
            assert writes == [(0x41004494, 4, 128), (0x41004498, 4, 128)]
            assert not board.uart[4]
        elif command.endswith(b"log"):
            machine.emu_start(0x2C1C5, 0x3FFF0, timeout=1_000_000, count=20000)
            assert machine.reg_read(pc) == 0x3FFF0
            assert writes == [(0x20001BD8, 1, int(command == b"libre openlog"))]
        else:
            machine.emu_start(0x2C1C5, 0x37A70, timeout=1_000_000, count=20000)
            assert machine.reg_read(pc) == 0x37A70
            assert (machine.reg_read(r0), machine.reg_read(r1)) == (1, 208)
            body = bytes(machine.mem_read(machine.reg_read(r2), machine.reg_read(r3)))
            assert body.startswith(b"READ_")
            assert command == b"libre get 208 " + body


def test_empty_registry_is_inconclusive(usb, monkeypatch):
    monkeypatch.setattr(usb.subprocess, "check_output", lambda *a, **kw: b"")
    with pytest.raises(ValueError, match="no USB device inventory"):
        usb.registry()
