"""Synthetic bus tests and an optional offline V44 controller boot."""

import runpy
from pathlib import Path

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


def test_local_controller_radio():
    image = Path(__file__).parents[1] / "fw/host-images/A100_ATMEL_host.bin"
    if not image.is_file():
        pytest.skip("Optional private A100 controller image absent")
    pytest.importorskip("unicorn")
    board = emu["Board"](image.read_bytes(), rcause=0x40)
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
