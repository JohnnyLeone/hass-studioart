"""Replay p3957 Bluetooth UI commands offline, without a radio or NV store."""

import hashlib
from pathlib import Path

import pytest

IMAGE = (
    Path(__file__).parents[1]
    / "fw/extractions/83_IMAGE_NETWORK.extracted/8402C0/squashfs-root"
    / "system/lib/libbluetooth.so"
)
SHA = "dc711ebfa39885f199a684eae7ebdd2f0e4271e1bed9cb24e62e80d36e711747"


@pytest.mark.parametrize(
    ("command", "expected"),
    [
        (b"ON", ["init playback", "notify stack"]),
        (b"OFF", ["disconnect sink", "playback control", "exit source"]),
        # None enters the firmware source-switch callback directly.
        (
            None,
            [
                "BTSourceSwitch=1",
                "STOP",
                "notify stack",
                "disconnect sink",
                "playback control",
            ],
        ),
        (b"DISABLEBLE", ["unregister client", "unregister server", "GATT cleanup"]),
        (b"BTOUT", [("set env", 0x44, b"0\x00")]),
    ],
)
def test_bt_ui_dispatch(command, expected):
    """Run UI, profile disconnect and source exit paths up to service calls."""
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
    m = uc.Uc(uc.UC_ARCH_ARM, uc.UC_MODE_THUMB)
    m.mem_map(0, 0x2400000)
    m.mem_write(0, data[:0x20FD8])
    m.mem_write(0x229D8, data[0x219D8:0x231EC])
    control, text, adapter, gatt, server = range(0x2000000, 0x2005000, 0x1000)

    def put(addr, word):
        m.mem_write(addr, word.to_bytes(4, "little"))

    # Resolve globals normally filled in by the dynamic loader.
    put(0x238E0, 0x2006000)  # stack guard
    put(0x238EC, 0x24210)  # m_bBTConnected
    put(0x94F6D8, control)
    put(0x238D0, 0xA00000)
    # The A2DP sink, GATT profile and top-level adapter use distinct tables.
    audio, sink = 0x2007000, 0x2008000
    put(control + 0xA8, audio)
    put(control + 0xC0, sink)
    put(control + 0x13A, 1)
    put(sink + 12, 0x2100301)
    put(control + 0xBC, adapter)
    put(control + 0x6C, gatt)
    put(control + 0x90, 1)
    put(control + 0x94, 2)
    put(gatt + 12, server)
    put(server + 4, 0x2100001)
    put(gatt + 8, 0x2100101)
    put(adapter + 0x80, 0x2100201)
    calls = []

    # Follow the real functions behind these three PLT entries.
    local = {0xC6A0: 0xFEA9, 0xC5C8: 0x11CE5, 0xC5D4: 0x16D81}

    def external(m, address, size, _):
        a, b, n = (m.reg_read(reg) for reg in (r0, r1, r2))
        value = 0
        if address == 0xC2D4:  # bcmp
            value = int(m.mem_read(a, n) != m.mem_read(b, n))
        elif address in local:
            m.reg_write(pc, local[address])
            return
        elif address == 0xC874:
            assert m.mem_read(a, 15) == b"BTSourceSwitch\0"
            assert m.mem_read(b, 2) == b"1\0"
            calls.append("BTSourceSwitch=1")
        elif address == 0xC880:
            assert m.mem_read(b, 5) == b"STOP\0"
            calls.append("STOP")
        elif address == 0xC670:
            calls.append(("set env", a, bytes(m.mem_read(b, 2))))
        elif address == 0x2100000:
            calls.append({1: "unregister client", 2: "unregister server"}[a])
        elif address != 0xC1D8:  # logging
            calls.append(
                {
                    0xC5BC: "init playback",
                    0xC208: "playback control",
                    0xCBE0: "exit source",
                    0x2100100: "GATT cleanup",
                    0x2100200: "notify stack",
                    0x2100300: "disconnect sink",
                }[address]
            )
        m.reg_write(r0, value)
        m.reg_write(pc, m.reg_read(lr))

    for start, end in [(0xC000, 0xDFFF), (0x2100000, 0x2100300)]:
        m.hook_add(uc.UC_HOOK_CODE, external, begin=start, end=end)
    if command is not None:
        m.mem_write(text, command + b"\0")
    m.reg_write(r0, control)
    m.reg_write(r1, text)
    m.reg_write(sp, 0x2300000)
    m.reg_write(lr, 0x2200001)
    start = 0x12455 if command is not None else 0x15DED
    m.emu_start(start, 0x2200000, timeout=1_000_000, count=10_000)
    assert m.reg_read(pc) == 0x2200000
    assert calls == expected
