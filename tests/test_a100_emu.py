"""Synthetic bus tests and an optional offline V44 controller boot."""

import json
import runpy
from pathlib import Path
from types import SimpleNamespace

import pytest

emu = runpy.run_path(str(Path(__file__).parents[1] / "tools/a100_emu.py"))


class Master:
    """Drive an I2CBus the way the bit-banged firmware does."""

    def __init__(self, bus):
        self.bus = bus
        self.scl = self.sda = 1
        self.bus.update(1, 1)

    def set(self, scl=None, sda=None):
        self.scl = self.scl if scl is None else scl
        self.sda = self.sda if sda is None else sda
        self.bus.update(self.scl, self.sda)

    def line(self):
        return self.bus.level[1]

    def start(self):
        self.set(sda=1)
        self.set(scl=1)
        self.set(sda=0)
        self.set(scl=0)

    def stop(self):
        self.set(sda=0)
        self.set(scl=1)
        self.set(sda=1)

    def write(self, byte):
        for bit in range(7, -1, -1):
            self.set(sda=byte >> bit & 1)
            self.set(scl=1)
            self.set(scl=0)
        self.set(sda=1)  # release for ACK
        self.set(scl=1)
        ack = self.line() == 0
        self.set(scl=0)
        return ack

    def read(self, last):
        value = 0
        self.set(sda=1)
        for _ in range(8):
            self.set(scl=1)
            value = value << 1 | self.line()
            self.set(scl=0)
        self.set(sda=1 if last else 0)
        self.set(scl=1)
        self.set(scl=0)
        self.set(sda=1)
        return value


def test_i2c_write_is_acked_and_stored():
    bus = emu["I2CBus"]("dsp", (0, 20), (1, 17), {0x38})
    m = Master(bus)
    m.start()
    assert m.write(0x70)
    assert m.write(0x40) and m.write(0xEB) and m.write(0x7F)
    m.stop()
    assert bus.log == [(0x38, [0x40, 0xEB, 0x7F], False)]
    assert bus.registers(0x38)[0x40] == 0xEB  # 8-bit pointer model
    m.start()
    assert not m.write(0x22)  # nobody at 0x11
    m.stop()


def test_i2c_read_returns_register_bytes():
    bus = emu["I2CBus"]("panel", (0, 27), (0, 28), {0x37})
    bus.registers(0x37)[0xAA:0xAC] = bytes([0xA5, 0x3C])
    m = Master(bus)
    m.start()
    assert m.write(0x6E) and m.write(0xAA)
    m.start()  # repeated START
    assert m.write(0x6F)
    assert m.read(last=False) == 0xA5
    assert m.read(last=True) == 0x3C
    m.stop()
    assert bus.log[-1] == (0x37, [0xA5, 0x3C], True)


def test_luci_frames_round_trip():
    ls9 = emu["LS9"]
    data = ls9.frame(0x02, 0xAAAA, bytes(5)) + ls9.frame(0x01, 0x5A, b"name")
    frames = list(emu["luci_frames_at"](data, 0))
    assert [(k, i, p) for k, i, p, _ in frames] == [
        (0x02, 0xAAAA, bytes(5)),
        (0x01, 0x5A, b"name"),
    ]
    # An incomplete frame at the end waits for more bytes.
    assert len(list(emu["luci_frames_at"](data[:-2], 0))) == 1


@pytest.fixture
def peer():
    board = SimpleNamespace(uart={4: bytearray(), 5: b""}, rx={4: bytearray()}, ticks=0)
    return emu["LS9"](board)


def test_ls9_ack_and_get_reply(peer):
    tx = peer.board.uart[4]
    rx = peer.board.rx[4]
    # Stock controller sends zero CRC. LS9 supplies CRC even on empty replies.
    tx.extend(bytes.fromhex("AA AA 02 00 0B 00 00 00 00 01"))
    peer.service()
    assert not rx
    tx.extend(b"1" + bytes.fromhex("AA AA 01 00 05 00 00 00 00 00"))
    peer.service()
    peer.service()
    assert rx == bytes.fromhex(
        "AA AA 02 00 0B 01 83 BB 00 00 AA AA 01 00 05 01 BE E7 00 04 33 39 35 37"
    )
    assert peer.received == [(2, 0x0B, b"1"), (1, 5, b"")]
    rx.clear()
    tx.extend(peer.frame(2, 0x40, b"22") + peer.frame(2, 0x70, b"data"))
    peer.service()
    assert not rx  # flagged IDs skip the normal SET acknowledgement


def test_ls9_restart_stops_old_stream_and_rearms_ready(peer):
    board = peer.board
    for _ in range(2):
        board.uart[5] += b"Open POWER..."
        peer.service()
        board.ticks += 500
        peer.service()
        peer.service()
        assert [i for _, i, _ in emu["luci_frames"](board.rx[4])] == [0xAAAA, 0x7C]
        peer.request_playback(4)
        board.uart[4].extend(peer.frame(2, 0x0B, b"1"))
        peer.service()
        assert peer.playback_enabled
        board.rx[4].clear()
        board.uart[5] += b"close POWER..."
        board.ticks += 1000
        peer.service()
        assert not board.rx[4] and not peer.playback_enabled


def test_ls9_playback_feedback(peer):
    def exchange(data=b"", elapsed=0):
        peer.board.uart[4].extend(data)
        peer.board.ticks += elapsed
        peer.service()
        rx = peer.board.rx[4]
        frames = list(emu["luci_frames"](rx))
        rx.clear()
        return frames

    peer.request_playback(4)
    assert exchange() == [(2, 0x0A, b"4")]
    assert exchange(peer.frame(2, 0x28, b"PLAY")) == [(2, 0x28, b"")]
    assert exchange(elapsed=2000) == []
    assert exchange(peer.frame(2, 0x0B, b"1")) == [
        (2, 0x0B, b""),
        (2, 0x32, b"4"),
        (2, 0x33, b"0"),
        (2, 0x31, b"0"),
    ]
    assert exchange(elapsed=999) == []
    assert exchange(elapsed=1) == [(2, 0x31, b"1000")]
    for action in (b"PAUSE", b"STOP"):
        assert exchange(peer.frame(2, 0x28, action)) == [
            (2, 0x28, b""),
            (2, 0x33, b"2"),
        ]
        assert exchange(elapsed=3000) == []
        assert exchange(peer.frame(2, 0x28, b"RESUME"))[:2] == [
            (2, 0x28, b""),
            (2, 0x33, b"0"),
        ]


def test_ls9_lost_ack_keeps_notifications_and_unrelated_replies(peer):
    peer.drop_acks(0x0B, 1)
    peer.request_playback(4)
    peer.board.rx[4].clear()
    allowed = peer.frame(2, 0x0B, b"1")
    peer.board.uart[4].extend(peer.frame(2, 6, b"44") + allowed[:-1])
    peer.service()
    assert not peer.dropped
    peer.board.ticks = 10
    peer.board.uart[4].extend(allowed[-1:])
    peer.service()
    peer.board.ticks = 1011
    peer.board.uart[4].extend(allowed)
    peer.service()
    assert peer.dropped == [(10, 0x0B)]
    assert list(emu["luci_frames"](peer.board.rx[4])) == [
        (2, 6, b""),
        (2, 0x32, b"4"),
        (2, 0x33, b"0"),
        (2, 0x31, b"0"),
        (2, 0x0B, b""),
        (2, 0x31, b"1000"),
    ]
    with pytest.raises(ValueError):
        peer.drop_acks(0x70, 1)
    with pytest.raises(ValueError):
        peer.drop_acks(0x0B, -1)


def test_panel_gesture():
    board = emu["Board"].__new__(emu["Board"])
    panel = emu["I2CBus"]("panel", (0, 27), (0, 28), {0x37})
    board.buses = [None, panel]
    samples = []
    board.run = lambda ms: samples.append((panel.registers(0x37)[0xAA], ms))
    board.gesture(2, 1, 8)
    assert samples == [(2, 80), (1, 80), (8, 80), (0, 520)]


def test_i2c_wide_device_uses_16_bit_register_addresses():
    bus = emu["I2CBus"]("dsp", (0, 20), (1, 17), {0x38}, wide={0x38})
    m = Master(bus)
    m.start()
    for byte in (0x70, 0x40, 0x02, 0x00, 0x01):
        assert m.write(byte)
    m.stop()
    assert bus.wide_memory[0x38] == {0x4002: 0x00, 0x4003: 0x01}
    # Reads from a 16-bit device return 0 unless a value is planted.
    bus.reads[0x38] = {0x0035: 0x5A}
    m.start()
    assert m.write(0x70) and m.write(0x00) and m.write(0x35)
    m.start()
    assert m.write(0x71)
    assert m.read(last=False) == 0x5A
    assert m.read(last=True) == 0x00
    m.stop()


def test_dsp_read_keeps_high_address_byte():
    bus = emu["I2CBus"]("dsp", (0, 20), (1, 17), {0x38}, wide={0x38})
    bus.reads[0x38] = {0x40FF: 0x55, 0x4100: 0xAA}
    m = Master(bus)
    m.start()
    for byte in (0x70, 0x40, 0xFF):
        assert m.write(byte)
    m.start()
    assert m.write(0x71)
    assert m.read(last=False) == 0x55
    assert m.read(last=True) == 0xAA
    m.stop()


def read_report(bus, limit=None):
    """Follow V44's 0x34790 register select, repeated START and length read."""
    m = Master(bus)
    m.start()
    assert m.write(0x80) and m.write(0x3E)
    m.start()
    assert m.write(0x81)
    size = m.read(last=not bus.pending)
    count = size if limit is None else min(limit, size)
    data = bytes(m.read(last=i == count - 1) for i in range(count))
    m.stop()
    return data


def radio_write(bus, data):
    m = Master(bus)
    m.start()
    assert m.write(0x80)
    for byte in bytes.fromhex(data):
        assert m.write(byte)
    m.stop()


def test_automatic_radio_reset_and_commands():
    radio = emu["AutomaticRadio"](chief=False)
    radio.advance(True)
    assert read_report(radio) == b"?\xa1\x01"
    assert read_report(radio) == b"?\xa2\x03"
    radio_write(radio, "c5")
    assert read_report(radio) == b"?\xa2\x03"
    radio_write(radio, "ca 00 1e")
    radio.advance(True)
    assert radio.role == 1 and not radio.pending
    radio.advance(False)
    radio.advance(True)
    assert read_report(radio) == b"?\xa1\x02"
    assert read_report(radio) == b"?\xa2\x03"
    radio_write(radio, "c1 01 04")
    assert read_report(radio) == b"?\xa3\x03\x04"
    for _ in range(99):
        radio.advance(True)
    assert not radio.pending
    radio.advance(True)
    assert read_report(radio) == b"?\xa3\x02\x04"
    assert read_report(radio) == b"?\xa4\x02\x04"
    assert read_report(radio) == b"?\xa7\x08\x00"
    assert read_report(radio).startswith(b"\x0f\x02\x01SIM000001")
    radio_write(radio, "c2")
    assert read_report(radio) == b"?\xa4\x01\x04"
    assert read_report(radio) == b"?\xa7\x00\x00"
    assert not radio.linked and not radio.pending


def test_automatic_radio_pairing_timeout_restart_and_cancel():
    radio = emu["AutomaticRadio"](partner=False, tick_ms=2)
    radio.advance(True)
    read_report(radio)
    read_report(radio)
    for _ in range(2):
        radio_write(radio, "c1 01 04")
        assert read_report(radio) == b"?\xa3\x03\x04"
        for _ in range(11_999):
            radio.advance(True)
        assert not radio.pending
    radio.advance(True)
    assert read_report(radio) == b"?\xa3\x01\x04"
    radio_write(radio, "c1 01 04")
    radio_write(radio, "c1 00")
    assert read_report(radio) == b"?\xa3\x03\x04"
    assert read_report(radio) == b"?\xa3\x01\x04"
    radio.partner = True
    for _ in range(12_001):
        radio.advance(True)
    assert not radio.pending and not radio.linked


@pytest.fixture
def paired_radio():
    radio = emu["AutomaticRadio"](tick_ms=2)
    radio.advance(True)
    radio_write(radio, "c1 01 04")
    for _ in range(200):
        radio.advance(True)
    while radio.pending:
        read_report(radio)
    assert radio.paired and radio.linked
    return radio


def test_link_loss_and_presence_expiry(paired_radio):
    radio = paired_radio
    for duration in (999, 1000):
        radio.partner = False
        for _ in range(duration):
            radio.advance(True)
        assert read_report(radio) == b"?\xa4\x01\x04"
        assert radio.paired and not radio.linked
        if duration == 1000:
            assert read_report(radio) == b"?\xa7\0\0"
        assert not radio.pending
        radio.partner = True
        for _ in range(1100):
            radio.advance(True)
        assert read_report(radio) == b"?\xa4\x02\x04"
        if duration == 1000:
            assert read_report(radio) == b"?\xa7\x08\0"
        assert radio.linked and not radio.pending


def test_radio_reset_retains_pairing_and_waits_for_info_exchange(paired_radio):
    radio = paired_radio
    radio.partner = False
    radio.advance(True)
    radio.advance(False)
    assert radio.paired and not radio.pending and not radio.linked
    radio.advance(True)
    assert read_report(radio) == b"?\xa1\x02"
    assert read_report(radio) == b"?\xa2\x03"
    assert not radio.pending
    radio.partner = True
    radio.advance(True)
    assert read_report(radio) == b"?\xa4\x02\x04"
    assert read_report(radio) == b"?\xa7\x08\0"
    info = "10 1c 0f 02 01" + " 00" * 25
    radio.respond_info = False
    radio_write(radio, info)
    radio.respond_info = True
    radio_write(radio, info[:-3])
    assert not radio.pending
    radio_write(radio, info)
    assert read_report(radio).startswith(b"\x0f\x02\x01SIM000001")
    assert not radio.pending


def test_unpair_during_outage_prevents_recovery(paired_radio):
    radio = paired_radio
    radio.partner = False
    radio.advance(True)
    radio_write(radio, "c2")
    assert read_report(radio) == b"?\xa4\x01\x04"
    assert read_report(radio) == b"?\xa7\0\0"
    radio.partner = True
    radio.advance(True)
    assert not radio.pending
    radio.advance(False)
    radio.advance(True)
    read_report(radio)
    read_report(radio)
    assert not radio.paired and not radio.linked and not radio.pending


def test_independent_presence_and_unpair(paired_radio):
    radio = paired_radio
    sub = radio.subwoofer = emu["B100"]()
    radio.advance(True)
    assert read_report(radio) == b"?\xa4\x02\x01"
    assert read_report(radio) == b"?\xa7\x09\x01"
    assert read_report(radio) == sub.info()
    radio.partner = False
    for _ in range(600):
        radio.advance(True)
    sub.online = False
    for _ in range(400):
        radio.advance(True)
    assert read_report(radio) == b"?\xa4\x01\x04"
    assert read_report(radio) == b"?\xa4\x01\x01"
    assert read_report(radio) == b"?\xa7\x01\x01"
    radio_write(radio, "10 03 0f 01 01")
    assert not radio.pending  # sub still present but unreachable
    for _ in range(600):
        radio.advance(True)
    assert read_report(radio) == b"?\xa7\0\0"
    radio.partner = sub.online = True
    radio.advance(True)
    assert read_report(radio) == b"?\xa4\x02\x04"
    assert read_report(radio) == b"?\xa4\x02\x01"
    assert read_report(radio) == b"?\xa7\x09\x01"
    assert read_report(radio) == sub.info()
    radio_write(radio, "c2")
    assert read_report(radio) == b"?\xa4\x01\x04"
    assert read_report(radio) == b"?\xa4\x01\x01"
    assert read_report(radio) == b"?\xa7\0\0"
    radio.advance(True)
    assert not radio.pending and not radio.paired and radio.subwoofer is None


def test_subwoofer_settings_and_reset():
    sub = emu["B100"]()
    radio = emu["AutomaticRadio"](subwoofer=sub)
    radio.advance(True)
    while radio.pending:
        read_report(radio)
    radio_write(radio, "10 0d 0f 01 05" + " 00" * 9 + " 2a")
    assert not radio.pending and sub.cross == 14
    for cmd, value in [(5, 42), (5, 101), (6, 50), (6, 255), (8, 0x82)]:
        header = bytes([15, 1, cmd]) + sub.ID
        radio_write(radio, f"10 0d {header.hex()} {value:02x}")
        assert read_report(radio) == header
    radio_write(radio, "10 03 0f 01 01")
    assert read_report(radio) == (
        bytes.fromhex("0f 01 01 0f 03 2a 32 82") + b"TESTSUB01Demo sub\0\0\0\0"
    )
    radio_write(radio, "10 07 0f 10 01 00 46 19 00")
    assert not radio.pending
    radio.advance(False)
    assert not sub.linked
    radio.advance(True)
    assert read_report(radio) == b"?\xa1\x02"
    assert read_report(radio) == b"?\xa2\x03"
    assert read_report(radio) == b"?\xa4\x02\x01"
    assert read_report(radio) == b"?\xa7\x01\x01"
    assert read_report(radio)[5:8] == bytes([70, 25, 0])


def test_delayed_subwoofer_snapshots_and_ack():
    sub = emu["B100"](delay_ms=4)
    radio = emu["AutomaticRadio"](subwoofer=sub, tick_ms=2)
    radio.advance(True)
    assert [read_report(radio) for _ in range(4)] == [
        b"?\xa1\x02",
        b"?\xa2\x03",
        b"?\xa4\x02\x01",
        b"?\xa7\x01\x01",
    ]
    initial = sub.info()
    radio.advance(True)
    radio_write(radio, "10 03 0f 01 01")
    header = b"\x0f\x01\x05" + sub.ID
    radio_write(radio, f"10 0d {header.hex()} 2a")
    assert sub.cross == 42
    radio.advance(True)
    radio_write(radio, "10 03 0f 01 01")
    radio.advance(True)
    assert not radio.pending
    radio.advance(True)
    assert read_report(radio) == initial
    assert not radio.pending
    radio.advance(True)
    assert read_report(radio) == initial
    assert read_report(radio) == header
    radio.advance(True)
    assert read_report(radio) == sub.info()
    assert not radio.pending


@pytest.mark.parametrize("event", ["reset", "loss", "unpair"])
def test_delayed_subwoofer_discards_old_link_replies(event):
    sub = emu["B100"](delay_ms=5)
    radio = emu["AutomaticRadio"](subwoofer=sub)
    radio.advance(True)
    radio_write(radio, "10 03 0f 01 01")
    if event == "reset":
        radio.advance(False)
    elif event == "loss":
        sub.online = False
        radio.advance(True)
        sub.online = True
    else:
        radio_write(radio, "c2")
    sub.cross = 42
    radio.advance(True)
    while radio.pending:
        assert read_report(radio).startswith(b"?")
    for _ in range(5):
        radio.advance(True)
    if event != "unpair":
        assert read_report(radio) == sub.info()
    assert not radio.pending


def test_radio_reports_and_active_low_ready():
    board = emu["Board"].__new__(emu["Board"])
    board.radio = bus = emu["RadioBus"]()
    board.buses = [bus]
    board.inputs = {0: 0xFFFFFFFF}
    board.port = {0: {"out": 0, "dir": 0}}
    assert read_report(bus) == b""
    assert board._port_in(0) & 32
    bus.demo()
    assert not board._port_in(0) & 32
    assert read_report(bus, limit=1) == b"?"
    # An interrupted report is retried from byte zero.
    assert read_report(bus) == b"?\xa1\x02"
    assert read_report(bus) == b"?\xa2\x03"
    assert read_report(bus) == b"?\xa3\x03\x04"
    assert read_report(bus) == b"?\xa3\x02\x04"
    assert read_report(bus) == b"?\xa4\x02\x04"
    assert read_report(bus) == b"?\xa7\x08\x00"
    assert not board._port_in(0) & 32
    assert read_report(bus) == b"\x0f\x02\x01SIM000001Demo partner\0\0\0\x04"
    assert board._port_in(0) & 32
    assert not bus.pending
    for malformed in (b"", bytes(32)):
        with pytest.raises(ValueError):
            bus.enqueue(malformed)


@pytest.fixture
def local_image():
    image = Path(__file__).parents[1] / "fw/host-images/A100_ATMEL_host.bin"
    if not image.is_file():
        pytest.skip("Optional private A100 controller image absent")
    pytest.importorskip("unicorn")
    return image.read_bytes()


@pytest.fixture
def local_board(local_image):
    return emu["Board"](local_image, rcause=0x40)


@pytest.mark.parametrize(
    ("cause", "mode", "power", "radio", "elapsed", "factory"),
    [
        (0x01, 0, 3, 3, 31000, False),
        (0x40, 2, 3, 3, 31000, False),
        (0x10, 1, 2, 3, 31000, False),
        (0x10, 1, 3, 0, 30000, False),
        (0x10, 1, 3, 0, 30001, True),
        (0x10, 1, 3, 3, 0, True),
    ],
)
def test_v44_reset_decision(local_image, cause, mode, power, radio, elapsed, factory):
    """Application entry only. The physical button and bootloader are unknown."""
    import unicorn
    from unicorn.arm_const import UC_ARM_REG_LR as lr
    from unicorn.arm_const import UC_ARM_REG_PC as pc
    from unicorn.arm_const import UC_ARM_REG_R0 as r0
    from unicorn.arm_const import UC_ARM_REG_R1 as r1

    board = emu["Board"](local_image, rcause=cause)
    m = board.uc
    calls = []

    def stub(machine, address, size, context):
        context.append((address, machine.reg_read(r0)))
        machine.reg_write(pc, machine.reg_read(lr))

    # Stub printing, reset flag/volume handling, D83, delays and settings
    # changes. Run the real reset selector, timer gate and LUCI dispatcher.
    for address in (
        0x3BAB8,
        0x39B28,
        0x3BC6C,
        0x38AC4,
        0x3D178,
        0x3D320,
        0x32A30,
        0x3A5EC,
        0x35A14,
    ):
        m.hook_add(unicorn.UC_HOOK_CODE, stub, calls, begin=address, end=address + 1)

    m.reg_write(lr, 0x3FFF1)
    m.emu_start(0x39E89, 0x3FFF0, timeout=1_000_000, count=20000)
    assert m.reg_read(pc) == 0x3FFF0
    assert m.mem_read(0x2000015B, 1)[0] == mode
    m.mem_write(0x20000151, bytes([power]))
    m.mem_write(0x20001BC1, bytes([radio]))
    m.mem_write(0x20003A28, elapsed.to_bytes(4, "little"))
    calls.clear()
    m.reg_write(lr, 0x3FFF1)
    # Stop on either return or entry into the serializer, even on regression.
    m.hook_add(
        unicorn.UC_HOOK_CODE,
        lambda machine, *_: machine.emu_stop(),
        begin=0x37A70,
        end=0x37A71,
    )
    m.emu_start(0x35045, 0x3FFF0, timeout=1_000_000, count=20000)
    assert not board.uart[4]
    if factory:
        assert m.reg_read(pc) == 0x37A70
        assert (m.reg_read(r0), m.reg_read(r1)) == (2, 0x96)
        assert (0x3A5EC, 5) in calls
        assert any(addr == 0x35A14 for addr, _ in calls)
    else:
        assert m.reg_read(pc) == 0x3FFF0
        assert not calls


def test_local_controller_retry(local_image):
    radio = emu["AutomaticRadio"](chief=False, partner=False)
    board = emu["Board"](local_image, rcause=0x40, radio=radio)
    status = {}
    attempts = {}
    for stage in emu["retry_demo"](board):
        status[stage] = board.uc.mem_read(0x20001BC0, 10)
        attempts[stage] = board.ls9.received.count((2, 0x0B, b"1"))
        if stage == "timeout":
            assert not radio.linked and not radio.pending
            assert board.uc.mem_read(0x20001B8C + 0x1C, 1) == b"\0"
            assert b"D83_pair_stop" in board.uart[5]
            assert b"D83_pair_success" not in board.uart[5]
            assert b'"source":4,"state":1' in board.uart[5]

    writes = [bytes(data) for _, data, read in radio.log if not read]
    assert writes.count(b"\xca\x00\x1e") == 1
    assert writes.count(b"\xc1\x01\x04") == 2
    assert b"\xc1\x00" not in writes
    assert status["boot"][:2] == b"\x01\x03"
    assert status["role change"][:2] == b"\x02\x03"
    assert status["role change"][9] == 1
    for stage in ("pairing", "before timeout"):
        assert status[stage][2] == 3 and status[stage][9] == 2
    assert status["timeout"][2] == 1 and status["timeout"][9] == 0
    assert status["pairing retry"][2:4] == b"\x02\x02"
    assert status["pairing retry"][5] == 8 and status["pairing retry"][9] == 0
    assert board.uc.mem_read(0x20001B8C, 9) == b"SIM000001"
    assert radio.linked and not radio.pending
    assert attempts["timeout"] == 6
    assert attempts["ACK recovery"] == attempts["pairing retry"] == 8
    lost = [t for t, msgid in board.ls9.dropped if msgid == 0x0B]
    assert len(lost) == 7
    assert all(990 <= lost[i + 1] - lost[i] <= 1010 for i in range(5))
    assert b'"source":1,"state":1' in board.uart[5]


def test_local_controller_recovery(local_image):
    radio = emu["AutomaticRadio"]()
    board = emu["Board"](local_image, rcause=0x40, radio=radio)
    states = {}
    requests = {}
    lists = {}
    start = 0
    for stage in emu["recovery_demo"](board):
        assert radio.paired
        status = board.uc.mem_read(0x20001BC0, 10)
        partner = board.uc.mem_read(0x20001B8C, 34)
        states[stage] = (status[3], status[5], partner[0x1C], partner[0x21])
        requests[stage] = sum(
            data[:5] == [0x10, 0x1C, 0x0F, 2, 1]
            for _, data, read in radio.log
            if not read
        )
        lists[stage] = [
            p[5:]
            for _, msgid, p in board.ls9.received[start:]
            if msgid == 0x70 and p[2:5] == b"\0\x03\x04"
        ]
        start = len(board.ls9.received)
        if stage == "restarting":
            assert not radio.running and not radio.linked
            assert partner == bytes(34)

    for stage in ("paired", "reconnected", "restored"):
        assert states[stage] == (2, 8, 1, 1)
        assert b'"name":"Demo partner","ID":"SIM000001"' in lists[stage][-1]
    assert states["brief loss"] == (1, 8, 1, 1)
    assert states["brief recovery"] == states["paired"]
    assert states["expired"] == (1, 0, 0, 0)
    assert b'"paired":[]' in lists["expired"][-1]
    assert states["awaiting info"] == (2, 8, 1, 0)
    assert requests["awaiting info"] == requests["expired"] + 1
    assert requests["reconnected"] == requests["awaiting info"] + 1
    assert requests["restored"] > requests["restarting"]
    assert board.uart[5].count(b"LS9 Reboot OK") == 2
    assert board.uart[5].count(b"D83_pair_success") == 1
    commands = [
        data for _, data, read in radio.log if not read and data[:1] in ([0xC1], [0xC2])
    ]
    assert commands == [[0xC1, 1, 4]]


def test_local_controller_dual(local_image):
    dsp = runpy.run_path(str(Path(__file__).parents[1] / "tools/a100_dsp.py"))
    radio = emu["AutomaticRadio"](subwoofer=emu["B100"]())
    board = emu["Board"](local_image, rcause=0x40, radio=radio)
    # Presence mask, boost, raw crossover, new full DSP download (if any).
    expected = {
        "both": (9, 0, 14, "DSP20E"),
        "boost": (9, 1, 70, "DSP21E"),
        "custom crossover": (9, 1, 42, None),
        "B100 only": (1, 1, 70, None),
        "A100 back": (9, 1, 70, None),
        "A100 only": (8, 1, 70, "DSP20E"),
        "B100 back": (9, 1, 70, "DSP21E"),
        "boost off": (9, 0, 14, "DSP20E"),
    }
    ls9_start = dsp_start = radio_start = uart_start = 0
    for stage in emu["dual_demo"](board):
        mask, boost, cross, program = expected.pop(stage)
        assert board.uc.mem_read(0x20001BC5, 1)[0] == mask
        assert board.uc.mem_read(0x20000161, 1)[0] == (boost and mask & 1)
        lists = [
            json.loads(p[5:])["paired"]
            for _, msgid, p in board.ls9.received[ls9_start:]
            if msgid == 0x70 and p[2:5] == b"\0\x03\x04"
        ]
        partners = {p["type"]: p for p in lists[-1]}
        assert ("A100" in partners) == bool(mask & 8)
        assert ("B100" in partners) == bool(mask & 1)
        if mask & 1:
            sub = partners["B100"]
            assert (sub["ID"], sub["boost"], sub["cross"]) == (
                "TESTSUB01",
                boost,
                cross,
            )
        assert radio.subwoofer.cross == cross
        if stage == "B100 only":
            writes = [bytes(x) for _, x, read in radio.log[radio_start:] if not read]
            assert b"B100:crossover 42" in board.uart[5][uart_start:]
            assert writes.index(b"\x10\x03\x0f\x01\x01") < writes.index(
                b"\x10\x0d\x0f\x01\x05TESTSUB01\x46"
            )
        downloads = {
            bytes(data)
            for _, data, read in board.buses[0].log[dsp_start:]
            if not read and len(data) > 100 and data[:2] in ([8, 0], [0, 0])
        }
        if program:
            addr, size, params, length = dsp["PROGRAMS"][program]
            addr -= dsp["BASE"]
            params -= dsp["BASE"]
            assert downloads == {
                b"\x08\0" + local_image[addr : addr + size],
                b"\0\0" + local_image[params : params + length],
            }
        else:
            assert not downloads
        ls9_start, dsp_start = len(board.ls9.received), len(board.buses[0].log)
        radio_start, uart_start = len(radio.log), len(board.uart[5])
    assert not expected
    assert not any(x and x[0] in (0xC1, 0xC2) for _, x, read in radio.log if not read)


def test_local_controller_dual_restart(local_image):
    sub = emu["B100"](phase=37, gain=0x82)
    radio = emu["AutomaticRadio"](subwoofer=sub)
    board = emu["Board"](local_image, rcause=0x40, radio=radio)
    start = 0
    states = {}
    for stage in emu["dual_demo"](board, restart=True):
        assert radio.paired and radio.subwoofer is sub
        a = board.uc.mem_read(0x20001B8C, 49)
        b = board.uc.mem_read(0x20001B58, 50)
        lists = [
            json.loads(p[5:])["paired"]
            for _, msgid, p in board.ls9.received[start:]
            if msgid == 0x70 and p[2:5] == b"\0\x03\x04"
        ]
        start = len(board.ls9.received)
        if stage == "restarting":
            assert not radio.running and not radio.linked and not sub.linked
            assert a[:9] == b[:9] == bytes(9)
            assert not (a[28] or a[33] or b[28] or b[37])
            assert (sub.cross, sub.phase, sub.gain) == (42, 37, 0x82)
            radio_start = len(radio.log)
            continue
        assert board.uc.mem_read(0x20001BC5, 1) == b"\x09"
        assert a[:9] == b"SIM000001" and a[28] == a[33] == b[28] == 1
        partners = {p["type"]: p for p in lists[-1]}
        assert partners["A100"]["ID"] == "SIM000001"
        states[stage] = partners["B100"]
        if stage == "awaiting B100":
            assert b[:9] == bytes(9) and b[37] == 0
            assert board.uc.mem_read(0x20000161, 1) == b"\x01"
            assert (sub.cross, sub.phase, sub.gain) == (0, 0, 0)
        else:
            assert b[:9] == sub.ID and b[37] == 1
    before = states["custom crossover"]
    assert (before["cross"], before["phase"], before["gain"]) == (42, 37, 4)
    pending = states["awaiting B100"]
    assert (pending["ID"], pending["version"], pending["cross"]) == ("", "V0/0", 0)
    restored = states["restored"]
    assert restored == {**before, "cross": 70}
    # The retry captured the sub after the first zero sync. Its late reply
    # supersedes the earlier reports, even with both identities now valid.
    assert states["settled"] == {**restored, "phase": 0, "gain": 6}
    assert (sub.cross, sub.phase, sub.gain) == (70, 0, 0)
    assert not radio.pending and not radio._delayed
    assert board.uart[5].count(b"LS9 Reboot OK") == 2
    writes = [bytes(x) for _, x, read in radio.log[radio_start:] if not read]
    assert sum(x.startswith(b"\x10\x1c\x0f\x02\x01") for x in writes) == 1
    request = b"\x10\x03\x0f\x01\x01"
    assert writes.count(request) == 2
    first = writes.index(request)
    retry = writes.index(request, first + 1)
    sync = bytes.fromhex("10 07 0f 10 01 00")
    assert first < writes.index(sync + bytes(3)) < retry
    assert (
        retry
        < writes.index(sync + bytes([70, 37, 0x82]))
        < writes.index(sync + bytes([70, 0, 0]))
    )
    assert not any(x and x[0] in (0xC1, 0xC2) for _, x, read in radio.log if not read)


def test_local_controller_radio(local_board):
    board = local_board
    board.radio.demo()
    board.run(11_000)
    assert not board.radio.pending
    assert b"D83_pairing...Position:4" in board.uart[5]
    assert b"D83_pair_success" in board.uart[5]
    assert b"D83_link_ok" in board.uart[5]
    assert b'"name":"Demo partner","ID":"SIM000001"' in board.uart[5]
    assert board.uc.mem_read(0x20001BC0, 4) == bytes([2, 3, 2, 2])
    partner = 0x20001B8C
    assert board.uc.mem_read(partner, 9) == b"SIM000001"
    for offset in (0x1C, 0x21):
        assert board.uc.mem_read(partner + offset, 1) == b"\x01"
    writes = [bytes(data) for _, data, read in board.radio.log if not read]
    assert b"\xc2" not in writes
    assert any(data.startswith(b"\x10\x1c\x0f\x02\x01") for data in writes)
    board.radio.enqueue(bytes.fromhex("3f a7 00 00"))
    board.run(1_000)
    assert not board.radio.pending
    for offset in (0x1C, 0x21):
        assert board.uc.mem_read(partner + offset, 1) == b"\x00"


@pytest.mark.parametrize(
    ("wake_offset_ms", "expected"), [(-60, b"RESUME"), (150, b"PAUSE")]
)
def test_local_controller_wake_order(local_board, wake_offset_ms, expected):
    """V44 can issue Pause without a touch gesture if Play beats Wake."""
    board = local_board
    peer = board.ls9
    board.run(11_000)
    peer.send(peer.frame(2, 0x70, bytes.fromhex("00 04 00 02 4D 00")))
    board.run(5000)
    assert board.uc.mem_read(0x20000151, 1) == b"\x04"
    first = len(peer.received)
    wake = peer.frame(2, 0x70, bytes.fromhex("00 03 00 02 33"))
    if wake_offset_ms < 0:
        peer.send(wake)
        board.run(-wake_offset_ms)
        peer.request_playback(31)
    else:
        peer.request_playback(31)
        board.run(wake_offset_ms)
        peer.send(wake)
    board.run(3500)
    frames = peer.received[first:]
    assert (2, 0x0B, b"1") in frames
    assert [p for k, i, p in frames if k == 2 and i == 0x28] == [expected]
    assert board.uc.mem_read(0x20000151, 1) == b"\x03"


def test_local_controller_playback(local_board):
    board = local_board
    states = {}
    console = {}
    start = 0
    for stage in emu["playback_demo"](board):
        # Power, selected source, volume and effective play status in V44.
        states[stage] = tuple(
            board.uc.mem_read(addr, 1)[0]
            for addr in (0x20000151, 0x20001355, 0x20001334, 0x2000002E)
        )
        console[stage] = board.uart[5][start:]
        start = len(board.uart[5])

    frames = board.ls9.received
    assert board.uc.mem_read(0x20000022, 4) == b"3957"
    assert frames.count((2, 0x0B, b"1")) == 1
    assert [p for k, i, p in frames if k == 2 and i == 0x28] == [
        b"PAUSE",
        b"RESUME",
        b"NEXT",
        b"PREV",
        b"STOP",
        b"RESUME",
    ]
    assert [p for _, i, p in frames if i == 0x40][-2:] == [b"22", b"20"]
    playing = (3, 4, 20, ord("0"))
    paused = (3, 4, 20, ord("2"))
    assert states["boot"][:3] == (3, 19, 20)
    assert states["playing"] == states["volume down"] == playing
    assert states["volume up"] == (3, 4, 22, ord("0"))
    assert states["pause"] == states["standby pending"] == paused
    assert states["resume"] == states["previous"] == playing
    assert states["standby"] == (4, 4, 20, ord("2"))
    assert states["wake"] == playing
    assert b"ID:024d" in console["standby pending"]
    assert b"DSP20E Mute:1" in console["standby"]
    assert b"DSPD amp mute:1" in console["standby"]
    assert b"Wakeup from 1;" in console["wake"]
    assert b"DSPD amp mute:0" in console["wake"]
    assert b"DSP20E Mute:0" in console["wake"]
    assert b'"source":4,"state":1,"volume":20' in console["wake"]
