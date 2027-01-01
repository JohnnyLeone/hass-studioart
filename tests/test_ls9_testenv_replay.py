"""Replay the p3957 testenv client. No network, Android IPC or real writes."""

import hashlib
import struct
from pathlib import Path

import pytest

IMAGE = (
    Path(__file__).parents[1]
    / "fw/extractions/83_IMAGE_NETWORK.extracted/8402C0/squashfs-root"
    / "system/bin/testenv"
)
SHA = "7b60e468f7e88858497a7e3ff03c5a16063c02b4116856c02ae6d3f2a732cefd"


@pytest.mark.parametrize(
    ("command", "result", "message"),
    [
        (b"getenv", 0, b"Value found"),
        (b"getenv", 1, b"not found"),
        (b"setenv", 0, b"updated successfully"),
        (b"setenv", 1, b"ERROR"),
        (b"/system/bin/getenv", None, b"Name can't be empty"),
    ],
)
def test_testenv_exit_path(command, result, message):
    """Run main with synchronous stubs. Do not model Binder thread scheduling."""
    if not IMAGE.is_file():
        pytest.skip("local LS9 firmware not extracted")
    uc = pytest.importorskip("unicorn")
    from unicorn.arm_const import UC_ARM_REG_LR as lr
    from unicorn.arm_const import UC_ARM_REG_PC as pc
    from unicorn.arm_const import UC_ARM_REG_R0 as r0
    from unicorn.arm_const import UC_ARM_REG_R1 as r1
    from unicorn.arm_const import UC_ARM_REG_R2 as r2
    from unicorn.arm_const import UC_ARM_REG_SP as sp

    data = IMAGE.read_bytes()
    assert hashlib.sha256(data).hexdigest() == SHA
    machine = uc.Uc(uc.UC_ARCH_ARM, uc.UC_MODE_THUMB)
    machine.mem_map(0, 0x20000)
    machine.mem_write(0, data[:0x3B88])
    machine.mem_write(0x5910, data[0x4910:0x5004])

    def string(address):
        return bytes(machine.mem_read(address, 128)).split(b"\0")[0]

    machine.mem_write(0x5EAC, struct.pack("<I", 0x8000))
    write = command == b"setenv"
    machine.mem_write(
        0x9000, struct.pack("<4I", 0x9100, 0x9200, 0x9300 if write else 0, 0)
    )
    machine.mem_write(0x9100, command + b"\0")
    machine.mem_write(0x9200, b"BT_CONTROLLER\0")
    machine.mem_write(0x9300, b"3\0")
    events = []

    def external(m, address, size, user):
        x, y, z = (m.reg_read(reg) for reg in (r0, r1, r2))
        if address == 0x1E4C:  # new callback
            m.reg_write(r0, 0xA000)
        elif address in (0x1E58, 0x1E64, 0x1E70, 0x1E7C):
            pass  # constructors and incStrong
        elif address == 0x1E88:
            assert string(x) == b"ssid"
            events.append("register")
        elif address == 0x1E94:
            if m.reg_read(lr) == 0x2445:
                events.append("release")
        elif address == 0x1EA0:  # ProcessState::self
            m.mem_write(x, struct.pack("<I", 0xB000))
            m.mem_write(0xB000, struct.pack("<I", 0xB100))  # mock vtable
        elif address == 0x1EAC:
            events.append("pool")
        elif address == 0x1EB8:
            m.reg_write(r0, int(string(x) != string(y)))
        elif address in (0x1F00, 0x1EC4):
            assert string(x) == b"BT_CONTROLLER"
            assert address == (0x1EC4 if write else 0x1F00)
            if write:
                assert string(y) == b"3"
            elif result == 0:
                m.mem_write(y, b"3\0")
            events.append("helper")
            m.reg_write(r0, result)
        elif address == 0x1F30:
            assert message in string(y)
            events.append("print")
        elif address == 0x1F18:
            assert b"closed successfully" in string(z)
            events.append("log")
        else:
            pytest.fail(f"unexpected external call at {address:#x}")
        m.reg_write(pc, m.reg_read(lr))

    machine.hook_add(uc.UC_HOOK_CODE, external, begin=0x1E08, end=0x2187)
    machine.reg_write(sp, 0x1F000)
    machine.reg_write(r0, 3 if write else 2)
    machine.reg_write(r1, 0x9000)
    machine.reg_write(lr, 0x10001)
    machine.emu_start(0x22AD, 0x10000, timeout=1_000_000, count=1000)
    assert machine.reg_read(pc) == 0x10000
    assert machine.reg_read(r0) == 0
    expected = ["register", "pool"]
    if result is not None:
        expected.append("helper")
    assert events == [*expected, "print", "log", "release"]
