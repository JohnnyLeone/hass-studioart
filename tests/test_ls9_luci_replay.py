"""Offline LUCI restart replay. Local build 3957 and optional Unicorn only.

Execute Thumb code for listener registration, death, queueing and dispatch.
Stub Android containers (one message ID), reference operations, locks, heap
and Binder calls. No speaker connection, actual scheduling or IPC here.
"""

import hashlib
import struct
from collections import Counter
from pathlib import Path

import pytest

IMAGE = (
    Path(__file__).parents[1]
    / "fw/extractions/83_IMAGE_NETWORK.extracted/8402C0/squashfs-root"
    / "system/bin/luci_service"
)
SHA = "3894bc688521669d7ffaf91dc646a79d4e7671d78be92832c48c98e1255ec04e"


@pytest.mark.parametrize("cleanup", ["before", "after", "link_failed"])
def test_registration_and_backlog(cleanup):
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
    m.mem_map(0, 0x200000)
    m.mem_write(0, data[:0x1D1A8])
    m.mem_write(0x1EFCC, data[0x1DFCC:0x21148])

    def put(addr, *words):
        m.mem_write(addr, struct.pack(f"<{len(words)}I", *words))

    def word(addr):
        return int.from_bytes(m.mem_read(addr, 4), "little")

    def run(start, *args, end=0x100000, stack=0x1F0000):
        for reg, value in zip([r0, r1, r2], args, strict=False):
            m.reg_write(reg, value)
        m.reg_write(sp, stack)
        m.reg_write(lr, 0x100001)
        m.emu_start(start | 1, 0x100000, timeout=2000000, count=100000)
        assert m.reg_read(pc) == end

    transport, server, head, box = 0x60000, 0x61000, 0x62000, 0x63000
    old, new, vtable = 0x70000, 0x70100, 0x70200
    key, slot, ids, arg = 0x40, 0x71000, 0x72000, 0x73000
    notify, link = 0x110000, 0x110100
    dead_object = 0xFFFFFFE0  # Binder -EPIPE
    put(transport + 16, vtable)
    put(transport + 0x4C, slot, 1)
    put(slot, key)
    put(ids + 4, slot, 1)
    put(vtable + 16, notify | 1, 0, link | 1)
    put(old, vtable)
    put(new, vtable)
    put(server + 12, transport)
    put(server + 0x6C, head)
    put(head, 0, head, head)
    put(0x22180 + 4 * key, box)
    m.mem_write(box + 13, b"\x01")  # skip response fan-out
    calls, linked, locks = [], [], set()
    allocations, refs = {}, Counter()
    pool = 0x80000
    pause = False

    def hook(u, a, size, _):
        nonlocal pool
        if 0x7218 <= a < 0x17638 and a != 0x8A60:
            return
        x, y, z = map(u.reg_read, (r0, r1, r2))
        if a == 0x690C:
            assert x not in locks
            locks.add(x)
        elif a == 0x6924:
            locks.remove(x)
        elif a in (0x66A8, 0x6780):  # new / malloc
            pool += 0x40
            allocations[pool] = x
            u.reg_write(r0, pool)
        elif a in (0x67E0, 0x6798):
            del allocations[x]
        elif a in (0x66B4, 0x66CC):
            refs[x] += 1 if a == 0x66B4 else -1
        elif a == 0x6750:
            u.mem_write(x, bytes(u.mem_read(y, z)))
        elif a == 0x6DC8:  # asBinder, one identity per proxy
            put(x, y)
        elif a == 0x6CC0:
            assert word(y) == key
            u.reg_write(r0, 0)
        elif a == 0x6BA0:
            put(x + 4, 0, 0)
        elif a in (0x6DBC, 0x6B7C):  # vector assignment / copy
            put(x + 4, word(y + 4), word(y + 8))
        elif a == 0x6A74:
            count = word(x + 8)
            put(0x75000 + 4 * count, word(y))
            put(x + 4, 0x75000, count + 1)
        elif a == 0x6C48:
            assert word(y) == key
            put(slot + 8, word(y + 8), word(y + 12))
        elif a == 0x6A5C:
            count = word(x + 8)
            assert y < count and z == 1
            for i in range(y, count - 1):
                put(word(x + 4) + 4 * i, word(word(x + 4) + 4 * i + 4))
            put(x + 8, count - 1)
        elif a == 0x6DEC:
            assert y == 0
            u.reg_write(r0, slot)
        elif a == link:
            assert word(y) == transport + 16
            linked.append(x)
            u.reg_write(r0, dead_object if x == old and cleanup == "link_failed" else 0)
        elif a == notify:
            assert y == key and locks == {transport + 0x18}
            if pause:
                u.emu_stop()
                return
            calls.append(x)
            u.reg_write(r0, dead_object if x == old else 0)
        elif a == 0x8A60:  # accept the synthetic volume push
            u.reg_write(r0, 1)
        elif a not in (0x6684, 0x669C, 0x68A0, 0x68AC, 0x6918, 0x6B28, 0x6CCC):
            raise AssertionError(hex(a))
        u.reg_write(pc, u.reg_read(lr))

    m.hook_add(uc.UC_HOOK_CODE, hook)
    put(arg, old)
    run(0xE214, transport, arg, ids)
    if cleanup == "link_failed":
        assert m.reg_read(r0) == dead_object
        assert word(slot + 12) == 1  # already inserted, no rollback
    else:
        run(0xE214, transport, arg, ids)
        assert word(slot + 12) == 1 and word(word(0x75000) + 12) == 2
    if cleanup == "before":
        run(0xE958, transport + 16, arg)
    put(arg, new)
    run(0xE214, transport, arg, ids)
    assert linked == ([old, new] if cleanup == "link_failed" else [old, old, new])
    if cleanup == "after":
        run(0xE960, transport, key, 0)
        assert calls == [old, new]
        calls.clear()
        put(arg, old)
        run(0xE958, transport + 16, arg)
    recipients = [old, new] if cleanup == "link_failed" else [new]
    assert word(slot + 12) == len(recipients)
    assert not locks

    # Stop inside the first notification. A producer on a separate stack
    # must still be able to acquire the queue lock and append messages.
    def enqueue(i):
        msg = 0x90000 + i * 0x40
        put(arg, msg)
        put(msg + 0xC, 2, 0x2AAAA, key << 16)
        put(msg + 0x24, msg + 0x30)
        m.mem_write(msg + 0x30, b"20")
        run(0xBE9C, server, arg, stack=0x1E0000)
        assert refs[msg] == 1

    enqueue(0)
    pause = True
    run(0xA2F0, server, end=notify)
    pause = False
    assert locks == {transport + 0x18}
    assert word(head + 8) == head
    consumer = m.context_save()
    for i in range(1, 41):
        enqueue(i)
    assert list(allocations.values()).count(12) == 40
    m.context_restore(consumer)
    m.emu_start(notify | 1, 0xA37E, timeout=2000000, count=100000)
    assert m.reg_read(pc) == 0xA37E  # empty queue, about to wait
    assert locks == {server + 0xD4}
    assert word(head + 4) == word(head + 8) == head
    assert calls == recipients * 41
    assert 12 not in allocations.values()
    assert list(allocations.values()).count(3) == 1  # one reusable mailbox buffer
    assert not any(n for p, n in refs.items() if p >= 0x90000)
