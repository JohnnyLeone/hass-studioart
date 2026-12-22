"""Run the stock A100 V44 controller image in an emulator, offline.

Boots the private ``A100_ATMEL_host.bin`` on a Cortex-M0+ model with enough
SAMD20 peripherals to reach the main loop. It prints the service console,
decodes LUCI frames sent to the LS9 and the transactions on the three
bit-banged I2C buses (DSP, touch/LED panel, Kleernet radio). Nothing is
sent to a real speaker. Needs the ``unicorn`` package (``pip install
unicorn``). See docs/CONTROLLER_REQUIREMENTS.md and docs/A100_BOOT.md.
"""

from __future__ import annotations

import argparse
import binascii
import hashlib
import json
import struct
from collections import deque
from dataclasses import dataclass, field
from pathlib import Path

V44 = "21ed2460b3a6e0258c3a24fc7980bb83f867990a52a4449470bb93ee1aa51803"
BASE = 0x2800
FLASH_SIZE = 0x40000
RAM, RAM_SIZE = 0x20000000, 0x8000
RETURN_TRAP = 0x3FFF0  # unused flash: injected handlers return here

SYSCTRL, GCLK, NVMCTRL, PORT = 0x40000800, 0x40000C00, 0x41004000, 0x41004400
SERCOM = {n: 0x42000800 + n * 0x400 for n in range(6)}
SYSTICK = 0xE000E010
VECTOR_SYSTICK = 15

# Fixed reads that report "ready" or "not busy" for polled status registers.
STATUS = {
    SYSCTRL + 0x0C: 0x000002DF,  # PCLKSR: oscillators, DFLL and BOD33 ready
    SYSCTRL + 0x4C: 0x0000000F,  # DPLLSTATUS: locked and clock ready
    GCLK + 0x01: 0x00,  # STATUS.SYNCBUSY clear
    0x40000400 + 0x18: 0x01,  # PM INTFLAG.CKRDY
    0x40001000 + 0x07: 0x00,  # WDT STATUS
    0x40001400 + 0x0A: 0x00,  # RTC STATUS
    0x40001800 + 0x01: 0x00,  # EIC STATUS
    NVMCTRL + 0x14: 0x01,  # INTFLAG.READY
    0x42004000 + 0x19: 0x00,  # ADC STATUS
    0x42004000 + 0x18: 0x01,  # ADC INTFLAG.RESRDY
}

# (name, SCL (group, pin), SDA (group, pin), responding 7-bit addresses)
I2C_BUSES = (
    ("dsp", (0, 20), (1, 17), {0x38}),
    ("panel", (0, 27), (0, 28), {0x37, 0x54}),
)


@dataclass
class I2CBus:
    """Decode a bit-banged open-drain bus and act as simple register devices.

    Each listed 7-bit address ACKs and keeps a 256-byte register file. A write
    sets the register pointer from its first data byte and stores the rest.
    A read returns bytes from the pointer onwards.
    """

    name: str
    scl: tuple[int, int]
    sda: tuple[int, int]
    devices: set[int]
    level: tuple[int, int] = (1, 1)
    clock: int = 0  # clocks seen in the current byte, 1-9
    shift: int = 0
    frame: list[int] = field(default_factory=list)
    drive_low: bool = False
    reading: bool = False
    address: int | None = None
    pointer: int = 0
    out: int = 0xFF
    acked_read: bool = False
    master_ack: bool = False
    files: dict[int, bytearray] = field(default_factory=dict)
    wide: set[int] = field(default_factory=set)  # 16-bit register addresses
    wide_memory: dict[int, dict[int, int]] = field(default_factory=dict)
    reads: dict[int, dict[int, int]] = field(default_factory=dict)
    log: list[tuple[int, list[int], bool]] = field(default_factory=list)

    def registers(self, address: int) -> bytearray:
        return self.files.setdefault(address, bytearray(256))

    def update(self, scl: int, sda_master: int) -> None:
        old_scl, old_sda = self.level
        sda = 0 if self.drive_low else sda_master
        if scl and old_scl and old_sda and not sda:
            self.finish()  # START or repeated START
        elif scl and old_scl and not old_sda and sda:
            self.finish()  # STOP
        elif scl and not old_scl:
            self.rising(sda)
        elif not scl and old_scl:
            self.falling()
        self.level = (scl, 0 if self.drive_low else sda_master)

    def rising(self, sda: int) -> None:
        self.clock += 1
        if self.clock <= 8 and not self.reading:
            self.shift = (self.shift << 1) | sda
        elif self.clock == 9 and self.reading:
            self.master_ack = sda == 0

    def falling(self) -> None:
        if self.reading and self.acked_read:
            if self.clock == 9:  # end of the address ACK: present byte 0
                self.acked_read = False
                self.load()
            return
        if self.reading:
            if self.clock == 9:  # end of a data byte and the master's ACK
                self.frame.append(self.out)
                mask = 0xFFFF if self.address in self.wide else 0xFF
                self.pointer = (self.pointer + 1) & mask
                if self.master_ack:
                    self.load()
                else:  # NACK: release SDA so the master can STOP
                    self.drive_low = False
                    self.clock = 0
            elif self.clock == 8:
                self.drive_low = False  # release for the master's ACK
            elif self.clock >= 1:
                self.drive_low = not (self.out >> (7 - self.clock)) & 1
            return
        if self.clock == 8:
            byte, self.shift = self.shift & 0xFF, 0
            self.frame.append(byte)
            if len(self.frame) == 1:
                self.address = byte >> 1
                if self.address in self.devices:
                    self.drive_low = True  # ACK the address
                    self.reading = self.acked_read = bool(byte & 1)
            elif self.address in self.devices:
                self.store(byte)
                self.drive_low = True  # ACK the data byte
        elif self.clock == 9:
            self.drive_low = False
            self.clock = 0

    def store(self, byte: int) -> None:
        """Set the register pointer from the first data byte(s), then store."""
        header = 2 if self.address in self.wide else 1
        index = len(self.frame) - 2  # data bytes after the address byte
        if index < header:
            self.pointer = (self.pointer << 8 | byte) if index else byte
            return
        if self.address in self.wide:
            self.wide_memory.setdefault(self.address, {})[self.pointer] = byte
            self.pointer = (self.pointer + 1) & 0xFFFF
        else:
            self.registers(self.address)[self.pointer] = byte
            self.pointer = (self.pointer + 1) & 0xFF

    def load(self) -> None:
        """Present the next register byte, driving its first bit now."""
        if self.address in self.wide:
            # Reads from 16-bit devices return 0: for the DSP that means a
            # silent level readback, so the Aux-In trigger stays quiet.
            self.out = self.reads.get(self.address, {}).get(self.pointer, 0)
        else:
            self.out = self.registers(self.address)[self.pointer]
        self.clock = 0
        self.drive_low = not (self.out >> 7) & 1

    def finish(self) -> None:
        if self.frame:
            self.log.append((self.frame[0] >> 1, self.frame[1:], self.reading))
        self.frame, self.clock, self.shift = [], 0, 0
        self.reading = self.drive_low = False


class RadioBus(I2CBus):
    """D83 report FIFO on register 0x3E. A short read leaves the report pending."""

    def __init__(self):
        super().__init__("radio", (1, 15), (0, 12), {0x40})
        self.pending: deque[bytes] = deque()
        self.response = b""

    def enqueue(self, payload: bytes) -> None:
        """Queue a controller-visible report, without the radio's internal FF."""
        if not 1 <= len(payload) <= 31:
            raise ValueError("Expected 1 to 31 bytes of D83 report data")
        self.pending.append(bytes([len(payload)]) + payload)

    def load(self) -> None:
        if len(self.frame) == 1 and self.pointer == 0x3E:
            self.response = self.pending[0] if self.pending else b"\0"
        if not self.response:
            super().load()
            return
        index = len(self.frame) - 1
        self.out = self.response[index] if index < len(self.response) else 0
        self.clock = 0
        self.drive_low = self.out < 0x80

    def finish(self) -> None:
        if self.response and self.response[0] and len(self.frame) > len(self.response):
            self.pending.popleft()
        self.response = b""
        super().finish()

    def demo(self) -> None:
        """Synthetic chief reports followed by a single A100 partner announcement."""
        for data in (
            "3f a1 02",  # chief
            "3f a2 03",  # radio version
            "3f a3 03 04",  # pairing at position 4
        ):
            self.enqueue(bytes.fromhex(data))
        self.partner_reports()

    def partner_reports(self, mask: int = 8) -> None:
        """One synthetic A100 partner at position 4 joins the group."""
        self.enqueue(bytes.fromhex("3f a3 02 04"))  # pairing succeeded
        self.enqueue(bytes.fromhex("3f a4 02 04"))  # link up
        self.report_presence(mask)
        self.partner_info()

    def report_presence(self, mask: int) -> None:
        # Assume the sub sets speaker type bit 0. V44 reads only the first mask.
        self.enqueue(bytes([0x3F, 0xA7, mask, mask & 1]))

    def partner_info(self) -> None:
        name = b"Demo partner".ljust(15, b"\0")
        self.enqueue(b"\x0f\x02\x01SIM000001" + name + b"\x04")


@dataclass
class B100:
    """Synthetic, already paired V15/3 sub at position 1."""

    online: bool = True
    linked: bool = False
    missing_ms: int = 0
    cross: int = 14
    phase: int = 25
    gain: int = 0  # signed magnitude, 0 dB
    delay_ms: int = 0  # simulated return path, including link announcements
    ID = b"TESTSUB01"

    def info(self) -> bytes:
        settings = bytes([15, 3, self.cross, self.phase, self.gain])
        return b"\x0f\x01\x01" + settings + self.ID + b"Demo sub".ljust(12, b"\0")

    def receive(self, payload: bytes) -> bytes | None:
        """Return the full info or the short ID reply for addressed settings."""
        if payload == b"\x0f\x01\x01":
            return self.info()
        if len(payload) == 7 and payload[:3] == b"\x0f\x10\x01":
            self.cross, self.phase, self.gain = payload[4:]
            return None
        if len(payload) != 13 or payload[:2] != b"\x0f\x01" or payload[3:12] != self.ID:
            return None
        command, value = payload[2], payload[12]
        if command == 5:
            if value <= 100:
                self.cross = value
        elif command == 6:
            if value <= 100:
                self.phase = value
        elif command == 8:
            self.gain = value
        else:
            return None
        return payload[:12]


class AutomaticRadio(RadioBus):
    """Controller-facing D83 model. The real radio tick period is unknown."""

    def __init__(
        self,
        *,
        chief: bool = True,
        partner: bool = True,
        tick_ms: int = 1,
        subwoofer: B100 | None = None,
    ):
        super().__init__()
        if tick_ms < 1:
            raise ValueError("Radio tick must be at least one emulated millisecond")
        self.tick_ms = tick_ms
        self.partner = partner
        self.subwoofer = subwoofer
        self.clock_ms = 0
        self._delayed: dict[int, list[bytes]] = {}
        self.role = self.saved_role = 2 if chief else 1
        self.running = False
        self.paired = False  # retained chief association, independent of link
        self.linked = False
        self.missing_ms = 0
        self.respond_info = True
        self.awaiting_info = False
        self.position = 4
        self.elapsed: int | None = None

    def advance(self, enabled: bool) -> None:
        """Sample PA16/PB08 and advance a pending pairing by one board ms."""
        self.clock_ms += 1
        if enabled != self.running:
            self.running = enabled
            self.elapsed = None
            self.linked = False
            self.missing_ms = 0
            self.awaiting_info = False
            if self.subwoofer:
                self.subwoofer.linked = False
                self.subwoofer.missing_ms = 0
            self.pending.clear()
            self._delayed.clear()
            self.response = b""
            if enabled:
                self.role = self.saved_role
                self.enqueue(bytes([0x3F, 0xA1, self.role]))
                self.enqueue(b"\x3f\xa2\x03")
        if not enabled:
            return
        if self.role == 2 and (self.paired or self.subwoofer):
            self._update_links()
        for reply in self._delayed.pop(self.clock_ms, ()):
            self.enqueue(reply)
        if self.elapsed is None:
            return
        self.elapsed += 1
        # Model the active window after state 1, not the initial 120 count.
        if self.elapsed >= 60 * 100 * self.tick_ms:
            self.stop_pairing()
        elif (
            self.role == 2
            and self.partner
            and self.position == 4
            and self.elapsed % (100 * self.tick_ms) == 0
        ):
            self.elapsed = None
            self.paired = True
            self.linked = True
            self.missing_ms = 0
            self.awaiting_info = False
            self.partner_reports(self._presence())

    def _sub_reply(self, payload: bytes) -> None:
        """Snapshot at send time. Later requests do not postpone earlier replies."""
        delay = self.subwoofer.delay_ms
        if delay < 0:
            raise ValueError("B100 delay must be nonnegative")
        if delay:
            self._delayed.setdefault(self.clock_ms + delay, []).append(payload)
        else:
            self.enqueue(payload)

    def _presence(self) -> int:
        mask = 8 if self.linked or self.missing_ms else 0
        sub = self.subwoofer
        if sub and (sub.linked or sub.missing_ms):
            mask |= 1
        return mask

    def _link(
        self, position: int, online: bool, linked: bool, remaining: int
    ) -> tuple[bool, int]:
        """Report A4 immediately and retain presence for five divided ticks."""
        if online != linked:
            self.enqueue(bytes([0x3F, 0xA4, 2 if online else 1, position]))
            remaining = 0 if online else 500 * self.tick_ms
        return online, max(0, remaining - 1)

    def _update_links(self) -> None:
        before = self._presence()
        if self.paired and (self.elapsed is None or self.linked or not self.partner):
            self.linked, self.missing_ms = self._link(
                4, self.partner, self.linked, self.missing_ms
            )
        sub = self.subwoofer
        announce = sub and sub.online and not sub.linked
        if sub:
            if sub.linked and not sub.online:
                self._delayed.clear()
            sub.linked, sub.missing_ms = self._link(
                1, sub.online, sub.linked, sub.missing_ms
            )
        after = self._presence()
        if after != before:
            self.report_presence(after)
            if after & 8 and not before & 8:
                self.awaiting_info = True
        if sub and announce:
            self._sub_reply(sub.info())

    def stop_pairing(self) -> None:
        self.elapsed = None
        self.enqueue(bytes([0x3F, 0xA3, 1, self.position]))

    def finish(self) -> None:
        # Process complete host writes only, never the length-prefixed reads.
        if self.running and self.frame and self.frame[0] == 0x80:
            match self.frame[1:]:
                case [0xC5]:
                    self.enqueue(b"\x3f\xa2\x03")
                case [0xCA, role, 0x1E]:
                    self.saved_role = 1 if role else 2  # applied on reset
                case [0xC1, 0]:
                    self.stop_pairing()
                case [0xC1, start, position] if start:
                    self.position = position
                    self.elapsed = 0
                    self.enqueue(bytes([0x3F, 0xA3, 3, position]))
                case [0xC2]:
                    self.elapsed = None
                    self.paired = False
                    if self.linked:
                        self.enqueue(b"\x3f\xa4\x01\x04")
                    if self.subwoofer and self.subwoofer.linked:
                        self.enqueue(b"\x3f\xa4\x01\x01")
                    if self._presence():
                        self.enqueue(b"\x3f\xa7\x00\x00")
                    self.subwoofer = None
                    self._delayed.clear()
                    self.linked = False
                    self.missing_ms = 0
                    self.awaiting_info = False
                case [0x10, 0x1C, 0x0F, 2, 1, *data] if len(data) == 25:
                    if (
                        self.linked
                        and self.partner
                        and self.awaiting_info
                        and self.respond_info
                    ):
                        self.partner_info()
                        self.awaiting_info = False
                case [0x10, size, *payload] if size == len(payload):
                    sub = self.subwoofer
                    if sub and sub.online and sub.linked:
                        reply = sub.receive(bytes(payload))
                        if reply:
                            self._sub_reply(reply)
        super().finish()


class Board:
    """Unicorn machine with memory, peripherals and SysTick injection."""

    def __init__(
        self,
        image: bytes,
        settings: bytes | None = None,
        rcause: int = 0x10,
        *,
        radio: RadioBus | None = None,
    ):
        from unicorn import UC_ARCH_ARM, UC_MODE_MCLASS, UC_MODE_THUMB, Uc
        from unicorn.arm_const import UC_ARM_REG_PC, UC_ARM_REG_SP

        if hashlib.sha256(image).hexdigest() != V44:
            raise ValueError(
                "Expected the carved 243,028-byte A100 V44 controller image"
            )
        self.uc = uc = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
        uc.mem_map(0, FLASH_SIZE)
        uc.mem_write(0, b"\xff" * FLASH_SIZE)
        uc.mem_write(BASE, image)
        if settings:
            uc.mem_write(0x3E800, settings[:0x800])
        uc.mem_map(0x00800000, 0x10000)  # NVM calibration and user rows
        uc.mem_write(0x00800000, b"\xff" * 0x10000)
        uc.mem_map(RAM, RAM_SIZE)
        uc.mem_map(0xE0000000, 0xE000)
        uc.mmio_map(0xE000E000, 0x1000, self._scs_read, None, self._scs_write, None)
        uc.mem_map(0xE000F000, 0xF1000)
        self.scs: dict[int, int] = {}
        self.nvic_enabled = 0
        self.regs: dict[int, int] = {}
        self.port = {0: {"dir": 0, "out": 0}, 1: {"dir": 0, "out": 0}}
        self.uart: dict[int, bytearray] = {n: bytearray() for n in SERCOM}
        self.rx: dict[int, list[int]] = {n: [] for n in SERCOM}
        self.inten: dict[int, int] = dict.fromkeys(SERCOM, 0)
        self.rcause = rcause  # PM.RCAUSE: 0x10 external reset starts the LS9
        self.ls9 = LS9(self)
        self.buses = [I2CBus(n, scl, sda, set(dev)) for n, scl, sda, dev in I2C_BUSES]
        self.radio = radio if radio is not None else RadioBus()
        self.buses.append(self.radio)
        self.buses[0].wide = {0x38}  # the DSP uses 16-bit register addresses
        # Pull-ups by default. PA09 (wired P100 sense) low: no P100 attached.
        self.inputs = {0: 0xFFFFFFFF & ~(1 << 9), 1: 0xFFFFFFFF}
        self.ticks = 0
        self.in_handler = False
        for start in (0x40000000, 0x41000000, 0x42000000):
            uc.mmio_map(start, 0x10000, self._read, None, self._write, None)
        self._install_exception_return()
        self.vectors = struct.unpack_from("<48I", image, 0)
        uc.reg_write(UC_ARM_REG_SP, self.vectors[0])
        uc.reg_write(UC_ARM_REG_PC, self.vectors[1] | 1)
        install_region_tracking(self)

    # --- memory-mapped peripherals ---------------------------------------
    def _read(self, uc, offset, size, user):
        address = self._base(offset)
        if address in STATUS:
            return STATUS[address]
        if address == 0x40000438:  # PM.RCAUSE on the SAMD20
            return self.rcause
        group, reg = self._port_reg(address)
        if reg == 0x20:  # PORT IN
            return self._port_in(group)
        if group is None and (sercom := self._sercom(address)) is not None:
            reg = address - SERCOM[sercom]
            # SAMD20 USART layout: INTFLAG 0x0E, STATUS 0x10, DATA 0x18
            if reg == 0x0E:  # DRE and TXC, plus RXC while input is queued
                return 0x03 | (0x04 if self.rx[sercom] else 0)
            if reg == 0x10:  # STATUS, SYNCBUSY (bit 15) clear
                return 0
            if reg == 0x18 and self.rx[sercom]:
                return self.rx[sercom].pop(0)
        if 0x42002000 <= address < 0x42003C00 and address & 0x3FF in (0x08, 0x0F):
            return 0  # TCC SYNCBUSY / TC STATUS
        if address == 0x42004000 + 0x1A:  # ADC RESULT
            return 0x0BB8
        return self.regs.get(address, 0)

    def _write(self, uc, offset, size, value, user):
        address = self._base(offset)
        group, reg = self._port_reg(address)
        if group is not None:
            state = self.port[group]
            mask = value & 0xFFFFFFFF
            if reg == 0x00:
                state["dir"] = mask
            elif reg == 0x04:
                state["dir"] &= ~mask
            elif reg == 0x08:
                state["dir"] |= mask
            elif reg == 0x10:
                state["out"] = mask
            elif reg == 0x14:
                state["out"] &= ~mask
            elif reg == 0x18:
                state["out"] |= mask
            elif reg == 0x1C:
                state["out"] ^= mask
            self._update_buses()
        elif (sercom := self._sercom(address)) is not None:
            reg = address - SERCOM[sercom]
            if reg == 0x18:  # DATA
                self.uart[sercom].append(value & 0xFF)
            elif reg == 0x0D:  # INTENSET
                self.inten[sercom] |= value & 0xFF
            elif reg == 0x0C:  # INTENCLR
                self.inten[sercom] &= ~value & 0xFF
        self.regs[address] = value

    def _base(self, offset: int) -> int:
        # mmio callbacks receive offsets relative to their region. Recover the
        # absolute address from the region the CPU is using.
        return self._region + offset

    @property
    def _region(self) -> int:
        return self.__dict__.get("_current_region", 0x40000000)

    def _port_reg(self, address):
        if PORT <= address < PORT + 0x100:
            return (address - PORT) // 0x80, (address - PORT) % 0x80
        return None, None

    @staticmethod
    def _sercom(address):
        for n, start in SERCOM.items():
            if start <= address < start + 0x40:
                return n
        return None

    def _line(self, pin: tuple[int, int]) -> int:
        group, bit = pin
        state = self.port[group]
        if (state["dir"] >> bit) & 1 and not (state["out"] >> bit) & 1:
            return 0
        return 1

    def _update_buses(self) -> None:
        for bus in self.buses:
            bus.update(self._line(bus.scl), self._line(bus.sda))

    def _port_in(self, group: int) -> int:
        state = self.port[group]
        value = (state["out"] & state["dir"]) | (self.inputs[group] & ~state["dir"])
        if group == 0 and self.radio.pending:
            value &= ~(1 << 5)  # PA05 active low until the FIFO drains
        for bus in self.buses:
            for pin, level in ((bus.scl, bus.level[0]), (bus.sda, bus.level[1])):
                if pin[0] == group and not level:
                    value &= ~(1 << pin[1])
        return value & 0xFFFFFFFF

    # --- system control space: SysTick, NVIC and SCB ---------------------
    def _scs_read(self, uc, offset, size, user):
        if offset in (0x100, 0x180):  # ISER and ICER read back the enable mask
            return self.nvic_enabled
        return self.scs.get(offset, 0)

    def _scs_write(self, uc, offset, size, value, user):
        if offset == 0x100:
            self.nvic_enabled |= value
        elif offset == 0x180:
            self.nvic_enabled &= ~value
        else:
            self.scs[offset] = value

    # --- exceptions ---------------------------------------------------------
    def _install_exception_return(self) -> None:
        from unicorn import UC_HOOK_CODE

        self.uc.hook_add(
            UC_HOOK_CODE, self._exception_return, begin=RETURN_TRAP, end=RETURN_TRAP + 1
        )

    def _exception_return(self, uc, address, size, user):
        from unicorn.arm_const import (
            UC_ARM_REG_PC,
            UC_ARM_REG_SP,
            UC_ARM_REG_XPSR,
        )

        sp = uc.reg_read(UC_ARM_REG_SP)
        frame = struct.unpack("<8I", uc.mem_read(sp, 32))
        self._set_core(frame)
        uc.reg_write(UC_ARM_REG_SP, sp + 32)
        uc.reg_write(UC_ARM_REG_XPSR, (frame[7] & 0xF8000000) | 0x01000000)
        uc.reg_write(UC_ARM_REG_PC, frame[6] | 1)
        self.in_handler = False

    def _set_core(self, frame):
        from unicorn.arm_const import (
            UC_ARM_REG_LR,
            UC_ARM_REG_R0,
            UC_ARM_REG_R1,
            UC_ARM_REG_R2,
            UC_ARM_REG_R3,
            UC_ARM_REG_R12,
        )

        for reg, value in zip(
            (
                UC_ARM_REG_R0,
                UC_ARM_REG_R1,
                UC_ARM_REG_R2,
                UC_ARM_REG_R3,
                UC_ARM_REG_R12,
            ),
            frame[:5],
            strict=True,
        ):
            self.uc.reg_write(reg, value)
        self.uc.reg_write(UC_ARM_REG_LR, frame[5])

    def take_exception(self, number: int) -> None:
        """Stack a basic frame and jump to a vector, as the core would."""
        from unicorn.arm_const import (
            UC_ARM_REG_LR,
            UC_ARM_REG_PC,
            UC_ARM_REG_R0,
            UC_ARM_REG_R1,
            UC_ARM_REG_R2,
            UC_ARM_REG_R3,
            UC_ARM_REG_R12,
            UC_ARM_REG_SP,
            UC_ARM_REG_XPSR,
        )

        uc = self.uc
        regs = [
            uc.reg_read(r)
            for r in (
                UC_ARM_REG_R0,
                UC_ARM_REG_R1,
                UC_ARM_REG_R2,
                UC_ARM_REG_R3,
                UC_ARM_REG_R12,
                UC_ARM_REG_LR,
                UC_ARM_REG_PC,
            )
        ]
        sp = (uc.reg_read(UC_ARM_REG_SP) - 32) & ~3
        # Keep the condition flags: an interrupt can land between a compare
        # and its branch. Losing them sends delay loops round 2^32 times.
        apsr = uc.reg_read(UC_ARM_REG_XPSR) & 0xF8000000
        uc.mem_write(sp, struct.pack("<8I", *regs, 0x01000000 | apsr))
        uc.reg_write(UC_ARM_REG_SP, sp)
        uc.reg_write(UC_ARM_REG_LR, RETURN_TRAP | 1)
        uc.reg_write(UC_ARM_REG_PC, self.vectors[number] | 1)
        self.in_handler = True

    # --- running ----------------------------------------------------------
    def gesture(self, *masks: int, hold_ms: int = 80, release_ms: int = 520) -> None:
        """Drive successive MBR3 button states, then release for V44 debounce."""
        panel = self.buses[1].registers(0x37)
        try:
            for mask in masks:
                panel[0xAA] = mask
                self.run(hold_ms)
        finally:
            panel[0xAA] = 0
        self.run(release_ms)

    def systick_enabled(self) -> bool:
        return self.scs.get(SYSTICK - 0xE000E000, 0) & 0b11 == 0b11

    def run(self, milliseconds: int, per_ms: int = 48_000) -> None:
        """Advance the existing machine so reports can be queued between runs."""
        from unicorn.arm_const import UC_ARM_REG_PC

        uc = self.uc
        for _ in range(milliseconds):
            # Up to 12 received bytes per millisecond (about 115,200 baud):
            # the handler takes one byte per SERCOM4 interrupt.
            budget = per_ms
            for _chunk in range(12):
                self.ls9.service()
                waiting = self.rx[4] and self.inten[4] & 0x04 and self.irq_enabled(11)
                if not waiting or budget <= 2000:
                    break
                if not self.in_handler:
                    self.take_exception(16 + 11)  # SERCOM4, the LS9 link
                self._step(uc.reg_read(UC_ARM_REG_PC), 2000)
                budget -= 2000
            self._step(uc.reg_read(UC_ARM_REG_PC), budget)
            self.ticks += 1
            if isinstance(self.radio, AutomaticRadio):
                self.radio.advance(
                    bool(
                        self.port[0]["out"] & (1 << 16)
                        and self.port[1]["out"] & (1 << 8)
                    )
                )
            if not self.in_handler and self.systick_enabled():
                self.take_exception(VECTOR_SYSTICK)

    def _step(self, pc: int, count: int) -> int:
        from unicorn import UcError
        from unicorn.arm_const import UC_ARM_REG_PC

        try:
            self.uc.emu_start(pc | 1, 0, count=count)
        except UcError as error:
            raise RuntimeError(
                f"stopped at 0x{self.uc.reg_read(UC_ARM_REG_PC):08X}: {error}"
            ) from error
        return self.uc.reg_read(UC_ARM_REG_PC)

    def irq_enabled(self, irq: int) -> bool:
        return bool(self.nvic_enabled >> irq & 1)


class LS9:
    """LUCI UART peer with a small, opt-in network playback model."""

    # Build 3957 normal SET path, table byte +13 clear (see HARDWARE.md).
    # Only model known commands. Volume and tunnel data have that flag set.
    ACK_SETS = {0x06, 0x0B, 0x0C, 0x28, 0x46, 0x5B, 0x61, 0xD1, 0xD7}

    def __init__(self, board: Board, ready_delay_ms: int = 500):
        self.board = board
        self.parsed = 0
        self.ready_at: int | None = None
        self.ready_sent = False
        self.power_cursor = 0
        self.ready_delay_ms = ready_delay_ms
        self.received: list[tuple[int, int, bytes]] = []
        self.ack_losses: dict[int, int] = {}
        self.dropped: list[tuple[int, int]] = []
        self.pending_source: bytes | None = None
        self.playback_enabled = False
        self.next_position: int | None = None
        self.position_ms = 0

    @staticmethod
    def frame(kind: int, msgid: int, payload: bytes = b"", *, status: int = 0) -> bytes:
        header = struct.pack(">HBHB", 0xAAAA, kind, msgid, status)
        body = struct.pack(">H", len(payload)) + payload
        crc = binascii.crc_hqx(header + body, 0)
        return header + struct.pack(">H", crc) + body

    def send(self, data: bytes) -> None:
        self.board.rx[4].extend(data)

    def drop_acks(self, msgid: int, count: int) -> None:
        """Lose only the next count empty SET replies for this ID."""
        if msgid not in self.ACK_SETS or count < 0:
            raise ValueError("Expected a modelled SET acknowledgement and count >= 0")
        self.ack_losses[msgid] = count

    def request_playback(self, source: int) -> None:
        """Ask V44 for the source and wait for IsAllowed before playing."""
        self.pending_source = str(source).encode()
        self.playback_enabled = False
        self.position_ms = 0
        self.next_position = None
        self.send(self.frame(2, 0x0A, self.pending_source))

    def _respond(self, kind: int, msgid: int, payload: bytes) -> None:
        if kind == 1:
            if msgid == 0x05:
                self.send(self.frame(1, msgid, b"3957", status=1))
            elif msgid == 0x5A:
                self.send(self.frame(1, msgid, b"A100 Speaker", status=1))
            elif msgid == 0xD0 and payload == b"READ_netif":
                self.send(self.frame(2, msgid, b"netif:auto"))
            return
        if kind != 2:
            return
        if msgid in self.ACK_SETS:
            if self.ack_losses.get(msgid, 0):
                self.ack_losses[msgid] -= 1
                self.dropped.append((self.board.ticks, msgid))
            else:
                self.send(self.frame(2, msgid, status=1))
        if msgid == 0x0B and self.pending_source is not None:
            source, self.pending_source = self.pending_source, None
            if payload != b"1":
                return
            self.playback_enabled = True
            self.send(self.frame(2, 0x32, source))
        elif msgid == 0x28 and self.playback_enabled:
            if payload in (b"PAUSE", b"STOP"):
                self.next_position = None
                self.send(self.frame(2, 0x33, b"2"))
                return
            if payload in (b"NEXT", b"PREV"):
                self.position_ms = 0
                return
            if payload not in (b"PLAY", b"RESUME"):
                return
        else:
            return
        self.send(self.frame(2, 0x33, b"0"))
        self.next_position = self.board.ticks

    def service(self) -> None:
        tx = bytes(self.board.uart[4])
        for kind, msgid, payload, end in luci_frames_at(tx, self.parsed):
            self.received.append((kind, msgid, payload))
            self.parsed = end
            self._respond(kind, msgid, payload)
        # A V44 app restart closes and reopens power on the same board.
        console = self.board.uart[5]
        if self.ready_at is not None:
            closed = console.find(b"close POWER", self.power_cursor)
            if closed >= 0:
                self.power_cursor = closed + len(b"close POWER")
                self.ready_at = self.next_position = self.pending_source = None
                self.ready_sent = self.playback_enabled = False
        if self.ready_at is None:
            opened = console.find(b"Open POWER", self.power_cursor)
            if opened >= 0:
                self.power_cursor = opened + len(b"Open POWER")
                self.ready_at = self.board.ticks + self.ready_delay_ms
        if self.next_position is not None and self.board.ticks >= self.next_position:
            self.send(self.frame(2, 0x31, str(self.position_ms).encode()))
            self.position_ms += 1000
            self.next_position = self.board.ticks + 1000
        if (
            not self.ready_sent
            and self.ready_at is not None
            and self.board.ticks >= self.ready_at
        ):
            self.send(self.frame(0x02, 0xAAAA, bytes(5)))  # UART_READY
            self.send(self.frame(0x02, 0x7C, b"0#1,0#2,0#3,0#4,0"))  # netstatus
            self.ready_sent = True


def luci_frames_at(data: bytes, start: int):
    """Yield (type, msgid, payload, end) for complete frames from ``start``."""
    i = start
    while (i := data.find(b"\xaa\xaa", i)) >= 0 and i + 10 <= len(data):
        length = struct.unpack_from(">H", data, i + 8)[0]
        if i + 10 + length > len(data):
            return
        kind, msgid = data[i + 2], struct.unpack_from(">H", data, i + 3)[0]
        yield kind, msgid, data[i + 10 : i + 10 + length], i + 10 + length
        i += 10 + length


def install_region_tracking(board: Board) -> None:
    """Give the mmio callbacks their absolute base address."""
    from unicorn import UC_HOOK_MEM_READ, UC_HOOK_MEM_WRITE

    def track(uc, access, address, size, value, user):
        board._current_region = address & 0xFFFF0000

    board.uc.hook_add(
        UC_HOOK_MEM_READ | UC_HOOK_MEM_WRITE, track, begin=0x40000000, end=0x42FFFFFF
    )


def luci_frames(data: bytes):
    """Yield (type, msgid, payload) for LUCI frames with remote ID 0xAAAA."""
    i = 0
    while (i := data.find(b"\xaa\xaa", i)) >= 0 and i + 10 <= len(data):
        kind, msgid = data[i + 2], struct.unpack_from(">H", data, i + 3)[0]
        length = struct.unpack_from(">H", data, i + 8)[0]
        yield kind, msgid, data[i + 10 : i + 10 + length]
        i += 10 + length


def playback_demo(board: Board):
    """Run one continuous V44 session, yielding at observable checkpoints."""
    board.run(11_000)
    yield "boot"
    board.ls9.request_playback(4)
    board.run(2000)
    yield "playing"
    board.gesture(0x04)
    yield "volume up"
    board.gesture(0x10)
    yield "volume down"
    # Play Status can change before the last Current Time expires (timer 11).
    board.gesture(0x01, release_ms=2520)
    yield "pause"
    board.gesture(0x01, release_ms=1120)
    yield "resume"
    board.gesture(0x02, 0x01, 0x08)
    yield "next"
    board.gesture(0x08, 0x01, 0x02)
    yield "previous"

    # Group 2 Standby now and Wake, inside LUCI Tunnel Data.
    board.ls9.send(LS9.frame(2, 0x70, bytes.fromhex("00 04 00 02 4D 00")))
    board.run(2800)
    yield "standby pending"
    board.run(1300)
    yield "standby"
    board.ls9.send(LS9.frame(2, 0x70, bytes.fromhex("00 03 00 02 33")))
    board.run(3000)
    yield "wake"


def retry_demo(board: Board):
    """Start as a secondary, let pairing expire, then retry with a partner."""
    pair = LS9.frame(2, 0x70, bytes.fromhex("00 03 00 03 01"))
    board.run(11_000)
    yield "boot"
    board.ls9.send(pair)
    board.run(4700)
    yield "role change"
    board.run(1100)
    yield "pairing"

    # Keep renderer notifications flowing even when all six ACKs are lost.
    board.ls9.drop_acks(0x0B, 6)
    board.ls9.request_playback(4)
    board.run(4500)
    yield "before timeout"
    board.run(2300)
    yield "timeout"

    board.ls9.drop_acks(0x0B, 1)
    board.ls9.request_playback(1)
    board.run(2700)
    yield "ACK recovery"
    board.radio.partner = True
    board.ls9.send(pair)
    board.run(1700)
    yield "pairing retry"


def recovery_demo(board: Board):
    """Pair once, lose the link, then restart V44 through the app tunnel."""
    radio = board.radio
    board.run(11_000)
    board.ls9.send(LS9.frame(2, 0x70, bytes.fromhex("00 03 00 03 01")))
    board.run(1600)
    yield "paired"
    radio.partner = False
    board.run(300)
    yield "brief loss"
    radio.partner = True
    board.run(700)
    yield "brief recovery"
    radio.partner = False
    board.run(1400)
    yield "expired"
    radio.respond_info = False
    radio.partner = True
    board.run(1200)
    yield "awaiting info"
    radio.respond_info = True
    board.run(3000)
    yield "reconnected"
    board.ls9.send(LS9.frame(2, 0x70, bytes.fromhex("00 04 00 02 4D 02")))
    board.run(4000)
    yield "restarting"
    board.run(8500)
    yield "restored"


def dual_demo(board: Board, *, restart: bool = False):
    """Poll group 3 after each change on a chief with two paired partners."""
    radio = board.radio
    radio.paired = True
    sub = radio.subwoofer

    def command(cmd: int, value: int | None = None) -> None:
        payload = b""
        if value is not None:
            payload = json.dumps(
                {"ID": sub.ID.decode(), "value": value}, separators=(",", ":")
            ).encode()
        frame = struct.pack(">HHB", 3 + len(payload), 3, cmd) + payload
        board.ls9.send(LS9.frame(2, 0x70, frame))

    def poll(ms: int) -> None:
        board.run(ms)
        command(0x03)
        board.run(300)

    poll(11_000)
    yield "both"
    command(0x12, 1)
    poll(3400)
    yield "boost"
    command(0x0B, 42)
    poll(600)
    yield "custom crossover"
    if restart:
        # Delay the announcement and solicited replies past V44's 3 s retry.
        sub.delay_ms = 5200
        board.ls9.send(LS9.frame(2, 0x70, bytes.fromhex("00 04 00 02 4D 02")))
        board.run(4000)
        yield "restarting"
        # Anchor the poll to link up. DSP startup time depends on CPU budget.
        for _ in range(60):
            if sub.linked:
                break
            board.run(100)
        else:
            raise RuntimeError("B100 link did not return after restart")
        poll(4200)
        yield "awaiting B100"
        poll(3200)  # allow the next periodic sync after full info arrives
        yield "restored"
        poll(8700)  # let the retry reply and all short ACKs arrive
        yield "settled"
        return
    radio.partner = False
    poll(1800)
    yield "B100 only"
    radio.partner = True
    poll(1600)
    yield "A100 back"
    sub.online = False
    poll(4000)
    yield "A100 only"
    sub.online = True
    poll(3400)
    yield "B100 back"
    command(0x12, 0)
    poll(3400)
    yield "boost off"


def report(board: Board) -> None:
    console = board.uart[5].decode("latin1")
    print(f"Emulated {board.ticks} ms")
    print("--- service console (SERCOM5) ---")
    print(console[-4000:])
    print("--- LUCI frames to the LS9 (SERCOM4) ---")
    for kind, msgid, payload in luci_frames(bytes(board.uart[4])):
        print(f"type 0x{kind:02X}  id 0x{msgid:04X}  {payload[:40]!r}")
    for bus in board.buses:
        print(f"--- I2C {bus.name}: {len(bus.log)} transactions ---")
        for address, data, read in bus.log[:40]:
            mode = "R" if read else "W"
            print(f"0x{address:02X} {mode} {bytes(data[:16]).hex(' ')}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    default = Path(__file__).resolve().parents[1] / "fw/host-images/A100_ATMEL_host.bin"
    parser.add_argument("--image", type=Path, default=default)
    parser.add_argument(
        "--ms", type=int, help="emulated milliseconds (3000, or 11000 for --radio-demo)"
    )
    demos = parser.add_mutually_exclusive_group()
    demos.add_argument(
        "--radio-demo",
        action="store_true",
        help="queue a synthetic A100 pairing and link sequence",
    )
    demos.add_argument(
        "--playback-demo",
        action="store_true",
        help="run a fixed sequence of playback, panel, standby and wake inputs",
    )
    demos.add_argument(
        "--retry-demo",
        action="store_true",
        help="exercise D83 role change, pairing timeout and lost LS9 acknowledgements",
    )
    demos.add_argument(
        "--recovery-demo",
        action="store_true",
        help="lose and recover a paired A100 link, then restart the controller",
    )
    demos.add_argument(
        "--dual-demo",
        action="store_true",
        help="exercise separate A100 and B100 outages and Bass Boost on one chief",
    )
    demos.add_argument(
        "--dual-restart-demo",
        action="store_true",
        help="restart a paired chief with delayed B100 replies",
    )
    args = parser.parse_args()
    dual = args.dual_demo or args.dual_restart_demo
    fixed_demo = args.playback_demo or args.retry_demo or args.recovery_demo or dual
    if fixed_demo and args.ms is not None:
        parser.error("--ms is only available for plain boot and --radio-demo")
    try:
        # A nonzero D83 version after an external reset selects factory recovery.
        demo = args.radio_demo or fixed_demo
        radio = None
        if args.retry_demo:
            radio = AutomaticRadio(chief=False, partner=False)
        elif args.recovery_demo:
            radio = AutomaticRadio()
        elif dual:
            sub = B100(phase=37, gain=0x82) if args.dual_restart_demo else B100()
            radio = AutomaticRadio(subwoofer=sub)
        board = Board(
            args.image.read_bytes(), rcause=0x40 if demo else 0x10, radio=radio
        )
        if args.radio_demo:
            board.radio.demo()
    except (OSError, ValueError, ImportError) as error:
        parser.error(str(error))
    try:
        if dual:
            for stage in dual_demo(board, restart=args.dual_restart_demo):
                mask = board.uc.mem_read(0x20001BC5, 1)[0]
                mode = board.uc.mem_read(0x20000161, 1)[0]
                a_info = board.uc.mem_read(0x20001B8C + 0x21, 1)[0]
                b_info = board.uc.mem_read(0x20001B58 + 0x25, 1)[0]
                sub = board.radio.subwoofer
                print(
                    f"{board.ticks:5} ms  {stage}: mask={mask:02X} "
                    f"A100 info={a_info} B100 info={b_info} "
                    f"DSP mode={mode} B100 cross={sub.cross} "
                    f"phase={sub.phase} gain=0x{sub.gain:02X}"
                )
        elif args.recovery_demo:
            for stage in recovery_demo(board):
                status = board.uc.mem_read(0x20001BC0, 10)
                partner = board.uc.mem_read(0x20001B8C, 34)
                print(
                    f"{board.ticks:5} ms  {stage}: A4={status[3]} "
                    f"mask={status[5]:02X} present={partner[0x1C]} "
                    f"info={partner[0x21]} paired={board.radio.paired}"
                )
        elif args.retry_demo:
            for stage in retry_demo(board):
                status = board.uc.mem_read(0x20001BC0, 10)
                requests = board.ls9.received.count((2, 0x0B, b"1"))
                print(
                    f"{board.ticks:5} ms  {stage}: role={status[0]} "
                    f"A3={status[2]} A4={status[3]} pairing={status[9]} "
                    f"IsAllowed={requests} dropped={len(board.ls9.dropped)}"
                )
        elif args.playback_demo:
            for stage in playback_demo(board):
                power = board.uc.mem_read(0x20000151, 1)[0]
                volume = board.uc.mem_read(0x20001334, 1)[0]
                playing = board.uc.mem_read(0x2000002E, 1) == b"0"
                print(
                    f"{board.ticks:5} ms  {stage}: power={power} "
                    f"volume={volume} playing={playing}"
                )
        else:
            default_ms = 11_000 if args.radio_demo else 3000
            board.run(default_ms if args.ms is None else args.ms)
    except RuntimeError as error:
        report(board)
        parser.exit(1, f"{error}\n")
    report(board)


if __name__ == "__main__":
    main()
